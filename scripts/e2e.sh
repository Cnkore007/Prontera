#!/usr/bin/env bash
# Starts a throwaway server and drives the full login path with ro3-bot.
# Usage: scripts/e2e.sh [role-name]
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/e2e-log.sh

role="${1:-Hero}"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/prontera-e2e.XXXXXX")"
http_port=$((15000 + $$ % 2000))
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

# A tiny client export: scene 10111's born point and one server NPC. The server reads the
# same `config/` + `sceneeditor/` layout as the C# server (tools/ConfigExport).
mkdir -p "$tmp/data/config" "$tmp/data/sceneeditor" "$tmp/data/skills"
cat > "$tmp/data/config/Localization_en.json" <<'EOF'
{"1": {"_iID": 1, "_kDes": "Prontera South Gate"},
 "2": {"_iID": 2, "_kDes": "E2E Guide"}}
EOF
cat > "$tmp/data/config/NPCConfig.json" <<'EOF'
{"7010001": {"_iID": 7010001, "_kName": [2], "_iCamp": 1},
 "150001": {"_iID": 150001, "_iNPCType": 1, "_iLevel": 5, "_iAttribute": 9001,
            "_iAI": 20000001, "_iCamp": 2, "_iElement": 3, "_iRace": 1, "_iSize": 1,
            "_iDrop": 900},
 "150002": {"_iID": 150002, "_iNPCType": 1, "_iLevel": 5, "_iAttribute": 9001,
            "_iAI": 20000004, "_iCamp": 2, "_iElement": 3, "_iRace": 1, "_iSize": 1,
            "_iDrop": 900},
 "150003": {"_iID": 150003, "_iNPCType": 1, "_iLevel": 1, "_iAttribute": 9002,
            "_iAI": 20000001, "_iCamp": 2, "_iElement": 3, "_iRace": 1, "_iSize": 1,
            "_iDrop": 900},
 "150004": {"_iID": 150004, "_iNPCType": 1, "_iNPCSubType": 4, "_iLevel": 5,
            "_iAttribute": 9003, "_iAI": 20000001, "_iCamp": 2, "_iElement": 3,
            "_iRace": 1, "_iSize": 1, "_iDrop": 900,
            "_kSkills": [5003301, 5003911, 5003912, 5003913]},
 "150010": {"_iID": 150010, "_iNPCType": 1, "_iLevel": 5, "_iAttribute": 9002,
            "_iAI": 20000005, "_iCamp": 2, "_iElement": 3, "_iRace": 1, "_iSize": 1,
            "_iDrop": 9010},
 "9001": {"_iID": 9001, "_iNPCType": 2, "_iNPCSubType": 12,
          "_iSubTypeValue": 100100, "_kName": [1], "_iCamp": 1,
          "_iInteractDistance": 3, "_iInteractID": [9002], "_iCTimes": [1, 0],
          "_iInterval": 0, "_kMultiverseArray": [0]}}
EOF
# The kill reward chain: NPCConfig._iDrop -> MultiverseGroupConfig -> NPCDropConfig
# environment 0 -> DropPoolConfig slot -> DropGroupConfig row. Every kill pays 120 Base EXP
# (item entry 100), enough to leave level 1 (BaseLvConfig asks 100).
cat > "$tmp/data/config/MultiverseGroupConfig.json" <<'EOF'
{"900": {"_iID": 900, "_iValue_default": 700}}
EOF
cat > "$tmp/data/config/NPCDropConfig.json" <<'EOF'
{"700": {"0": {"_iDropPool1": 500}},
 "7010": {"0": {"_iDropPool1": 510}}}
EOF
cat > "$tmp/data/config/DropPoolConfig.json" <<'EOF'
{"500": {"_iDropGroup_1": [10, 1000000, 1, 10], "_iDropGroup_2": [11, 1000000, 1, 1]},
 "510": {"_iDropGroup_1": [20, 1000000, 1, 1], "_iDropGroup_2": [21, 1000000, 1, 1],
         "_iDropGroup_3": [22, 1000000, 1, 1], "_iDropGroup_4": [23, 1000000, 1, 1],
         "_iDropGroup_5": [24, 1000000, 1, 1], "_iDropGroup_6": [25, 1000000, 1, 1],
         "_iDropGroup_7": [26, 1000000, 1, 1]}}
EOF
cat > "$tmp/data/config/DropGroupConfig.json" <<'EOF'
{"10": [{"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 120, "_iMaxNumber": 120},
        {"_iWeights": 1, "_kDropItem": 501, "_iMinNumber": 2, "_iMaxNumber": 2},
        {"_iWeights": 1, "_kDropItem": 7, "_iMinNumber": 50, "_iMaxNumber": 50},
        {"_iWeights": 1, "_kDropItem": 601, "_iMinNumber": 1, "_iMaxNumber": 1},
        {"_iWeights": 1, "_kDropItem": 604, "_iMinNumber": 1, "_iMaxNumber": 1},
        {"_iWeights": 1, "_kDropItem": 605, "_iMinNumber": 1, "_iMaxNumber": 1},
        {"_iWeights": 1, "_kDropItem": 606, "_iMinNumber": 1, "_iMaxNumber": 1},
        {"_iWeights": 1, "_kDropItem": 607, "_iMinNumber": 1, "_iMaxNumber": 1},
        {"_iWeights": 1, "_kDropItem": 608, "_iMinNumber": 2, "_iMaxNumber": 2},
        {"_iWeights": 1, "_kDropItem": 609, "_iMinNumber": 1, "_iMaxNumber": 1}],
 "11": [{"_iWeights": 1, "_kDropItem": 602, "_iMinNumber": 1, "_iMaxNumber": 1}],
 "20": [{"_iWeights": 1, "_kDropItem": 100, "_iMinNumber": 120, "_iMaxNumber": 120}],
 "21": [{"_iWeights": 1, "_kDropItem": 620, "_iMinNumber": 1, "_iMaxNumber": 1}],
 "22": [{"_iWeights": 1, "_kDropItem": 621, "_iMinNumber": 2, "_iMaxNumber": 2}],
 "23": [{"_iWeights": 1, "_kDropItem": 700, "_iMinNumber": 1, "_iMaxNumber": 1}],
 "24": [{"_iWeights": 1, "_kDropItem": 702, "_iMinNumber": 1, "_iMaxNumber": 1}],
 "25": [{"_iWeights": 1, "_kDropItem": 703, "_iMinNumber": 1, "_iMaxNumber": 1}],
 "26": [{"_iWeights": 1, "_kDropItem": 7, "_iMinNumber": 50, "_iMaxNumber": 50}]}
EOF
# The bag: item 501 is a stackable material in tab 1 (BackpackConfig capacity 60).
cat > "$tmp/data/config/ItemConfig.json" <<'EOF'
{"501": {"_iID": 501, "_iName": [1], "_iType": 9, "_iStackLimit": 100, "_iSort": 1,
         "_iQuality": 2, "_iIsUse": 1, "_iUseEffect": [[100, 1, 50, 0], [203, 9103]], "_kDecompose": [[7, 2]]},
 "7": {"_iID": 7, "_iName": [2], "_iType": 1},
 "601": {"_iID": 601, "_iName": [3], "_iType": 5, "_iEquipPart": 4, "_iSort": 2,
         "_iEquipId": 1},
 "602": {"_iID": 602, "_iName": [3], "_iType": 9, "_iStackLimit": 100, "_iSort": 3,
         "_iIsUse": 1, "_iUseEffect": [[101, 0], [104], [106]]},
 "603": {"_iID": 603, "_iName": [3], "_iType": 9, "_iStackLimit": 100, "_iSort": 4,
         "_kCombine": [[501, 1], [7, 10]]},
 "604": {"_iID": 604, "_iName": [3], "_iType": 9, "_iStackLimit": 100, "_iSort": 5,
         "_iIsUse": 1, "_iUseEffect": [[8], [102, 0], [104]]},
 "605": {"_iID": 605, "_iName": [3], "_iType": 9, "_iStackLimit": 100, "_iSort": 6,
         "_iIsUse": 1, "_iAward": 910, "_kAwardperformance": [5]},
 "606": {"_iID": 606, "_iName": [3], "_iType": 9, "_iStackLimit": 100, "_iSort": 7,
         "_iSubType": 303, "_iIsUse": 1, "_iAward": 911},
 "607": {"_iID": 607, "_iName": [3], "_iType": 9, "_iGroupUse": 1, "_iStackLimit": 99, "_iSort": 14,
         "_iIsUse": 1, "_iAward": 912, "_kAwardperformance": [5]},
 "608": {"_iID": 608, "_iName": [3], "_iType": 9, "_iGroupUse": 1, "_iStackLimit": 99, "_iSort": 15,
         "_iIsUse": 1, "_iAward": 913, "_kAwardperformance": [5]},
 "609": {"_iID": 609, "_iName": [3], "_iType": 9, "_iGroupUse": 1, "_iStackLimit": 99, "_iSort": 16,
         "_iSubType": 303, "_iIsUse": 1, "_iAward": 914},
 "620": {"_iID": 620, "_iName": [3], "_iType": 5, "_iEquipPart": 4, "_iSort": 8,
         "_iEquipId": 2, "_iLevelNeed": 1, "_iEnchantSlot": 2},
 "621": {"_iID": 621, "_iName": [3], "_iType": 9, "_iStackLimit": 100, "_iSort": 9,
         "_iSubType": 931},
 "700": {"_iID": 700, "_iName": [3], "_iType": 4, "_iSubType": 400, "_iCardPart": 3,
         "_iQuality": 1, "_iStackLimit": 5, "_iSort": 11, "_iIfSameCard": 1},
 "702": {"_iID": 702, "_iName": [3], "_iType": 4, "_iSubType": 400, "_iCardPart": 3,
         "_iQuality": 1, "_iStackLimit": 5, "_iSort": 12},
 "703": {"_iID": 703, "_iName": [3], "_iType": 4, "_iSubType": 400, "_iCardPart": 3,
         "_iQuality": 1, "_iStackLimit": 5, "_iSort": 13},
 "622": {"_iID": 622, "_iName": [3], "_iType": 5, "_iEquipPart": 4, "_iSort": 10,
         "_iEquipId": 2, "_iLevelNeed": 1}}
EOF
cat > "$tmp/data/config/EquipCraftConfig.json" <<'EOF'
{"3001": {"_iID": 3001, "_iRank": 1, "_iEquipType": 4, "_iOrangeGuarantee": 2,
          "_iRedGuarantee": 3, "_kCost": [[620, 1], [7, 5]], "_kQualityEquipID": [[5, 622]]}}
EOF
cat > "$tmp/data/config/EquipCraftQualityConfig.json" <<'EOF'
{"35": {"_iID": 35, "_iRank": 1, "_iQuality": 5, "_iWeight": 1}}
EOF
cat > "$tmp/data/config/ActionConfig.json" <<'EOF'
{"8": {"_iID": 8, "_iEXECHost": 0},
 "104": {"_iID": 104, "_iEXECHost": 0},
 "106": {"_iID": 106, "_iEXECHost": 0}}
EOF
cat > "$tmp/data/config/MultiverseGroupConfig.json" <<'EOF'
{"900": {"_iID": 900, "_iValue_default": 700},
 "910": {"_iType": 0, "_iValue_default": 902},
 "911": {"_iType": 0, "_iValue_default": 903},
 "912": {"_iType": 0, "_iValue_default": 904},
 "913": {"_iType": 0, "_iValue_default": 905},
 "914": {"_iType": 0, "_iValue_default": 906},
 "9010": {"_iID": 9010, "_iValue_default": 7010}}
EOF
cat > "$tmp/data/config/AwardConfig.json" <<'EOF'
{"902": [{"_kAward": [[7, 5, 0]]}],
 "903": [{"_kAward": [[501, 2, 0], [7, 5, 0]], "_kCondition": [[2, 1, 99]]}],
 "904": [{"_kEXP": [1, 120]}],
 "905": [{"_kEXP": [1, 120], "_kAward": [[501, 3, 0], [7, 5, 0]]}],
 "906": [{"_kEXP": [1, 120], "_kAward": [[501, 3, 0]]}]}
EOF
cat > "$tmp/data/config/EquipConfig.json" <<'EOF'
{"1": {"_iID": 1, "_iIfAppraise": 1, "_kBasicAttribute": [[101, 50]], "_iPower": 30},
 "2": {"_iID": 2, "_iIfAppraise": 1, "_kBasicAttribute": [[101, 20]], "_iPower": 10}}
EOF
# Enchant: the fixed star level admits the level-1 gear, the scroll row names the enchant
# and its cost, and one fixed EnchantIDConfig range makes the rolled attribute deterministic.
cat > "$tmp/data/config/PublicParamConfig.json" <<'EOF'
{"EnchantStarsLevel": [[1, 80], [2, 90]], "BaseToJobConversionPercent": 1000,
 "MvpJoinBankCap": 70, "MvpSideBankCap": 42, "VitalityInitCount": 500,
 "VitalityExtraLimit": 5000, "RelaxGVGStartMMR": 1000}
EOF
cat > "$tmp/data/config/DailyActivityConfig.json" <<'EOF'
{"200": {"_iID": 200, "_kTime": [0, 2400], "_kDay": [1, 2, 3, 4, 5, 6, 7]},
 "3304": {"_iID": 3304, "_iiLv": 50, "_iFunction": 5903, "_iTimeCtrlId": 1084}}
EOF
cat > "$tmp/data/config/TimeLimitConfig.json" <<'EOF'
{"1": {"_iTimeLimitId": 1084, "_iWeekStart": 0, "_iWeekEnd": 604799, "_strStateName": "Matching"}}
EOF
cat > "$tmp/data/config/LifeJobConfig.json" <<'EOF'
{"2": {"_iID": 2, "_iType": 2, "_iCondition": 0, "_iChangeConsume": []}}
EOF
cat > "$tmp/data/config/LifeFormulaConfig.json" <<'EOF'
{"20001": {"_iFormulaId": 20001, "_iJobId": 2, "_iVitalitycost": 20,
           "_kMultiverseArray": [0]}}
EOF
cat > "$tmp/data/config/LifeCollectionConfig.json" <<'EOF'
{"100100": {"_iCollectionId": 100100, "_iJobId": 2, "_iVitalitycost": 7,
            "_iCondition": 0, "_iMapIds": [10111], "_iDropId": [],
            "_iPlayParam": [0, 50], "_iNeedExp": 1, "_kMultiverseArray": [0]}}
EOF
cat > "$tmp/data/config/NPCInteractConfig.json" <<'EOF'
{"9002": {"_iStatusID": 5, "_iNPCCondition": 0, "_iCondition": 0, "_iButtenCond": 0}}
EOF
cat > "$tmp/data/config/RefreshInfo.json" <<'EOF'
{"1": {"_iID": 1, "_kUnitIDs": [[9001, 1]], "_iMinExistUnitNum": 1,
       "_iUnitNum": 1, "_iRefreshTime": 30}}
EOF
cat > "$tmp/data/config/LifeSkillConfig.json" <<'EOF'
{"1000": {"_iID": 1000, "_iFuctionType": 6, "_iGroup": 1000, "_iLevel": 1,
          "_iProbability": 10000, "_kFuctionDatas": [1], "_kFuctionExtraData": [],
          "_kSkillTags": [], "_kMultiverseArray": [0]}}
EOF
cat > "$tmp/data/config/LifeSkillSlots.json" <<'EOF'
{"1": {"_iID": 1, "_iJobId": 2, "_iSort": 1, "_kSkillpool": [[1000, 1000]],
       "_kRefreshcost": [], "_kMultiverseArray": [0]}}
EOF
cat > "$tmp/data/config/LifeJobTitleConfig.json" <<'EOF'
{"2": {"_iID": 2, "_iJobId": 2, "_iLevel": 2, "_iSlotId": 1,
       "_iCondition": 0, "_kUnlockcost": [], "_kMultiverseArray": [0]}}
EOF
cat > "$tmp/data/config/Enchantment.json" <<'EOF'
{"7001": {"_iID": 7001, "_iItem": [621], "_kEquipType": [4], "_iStars": 1,
          "_iPower": 25, "_kEnchanCost": [7, 5], "_iEnchantIDs": [7101],
          "_iEquipGroup": 1, "_iIfUnique": 0}}
EOF
cat > "$tmp/data/config/EnchantIDConfig.json" <<'EOF'
{"7101": {"_iID": 7101, "_kAttrs": [101, 7, 7]}}
EOF
cat > "$tmp/data/config/StrengthenTable.json" <<'EOF'
{"1": {"_iEquipType": 3, "_iStrengthenInterval": 1, "_iLev": 1, "_iPower": 40,
       "_kDeplete": [[7, 2]], "_kAttr": [[101, 5]]}}
EOF
cat > "$tmp/data/config/RefiningTable.json" <<'EOF'
{"1": {"_iEquipType": 3, "_iRefiningInterval": 1, "_iLev": 1, "_iPower": 50,
       "_iSuccess": 10000, "_kDeplete": [[7, 4]], "_kAttr": [[101, 7]]}}
EOF
cat > "$tmp/data/config/StrengthenEffectTable.json" <<'EOF'
{"1": {"_iEffectLev": 1, "_iPower": 20, "_kRequest": [1, 1], "_kEffect": [[101, 3]]}}
EOF
cat > "$tmp/data/config/RefiningEffectTable.json" <<'EOF'
{"1": {"_iEffectLev": 1, "_iPower": 30, "_kRequest": [1, 1], "_kEffect": [[101, 4]]}}
EOF
cat > "$tmp/data/config/BackpackConfig.json" <<'EOF'
{"1": {"_iID": 1, "_iTabCapacity": 60, "_iTabContent": [2, 3, 5, 9]},
 "2": {"_iID": 2, "_iTabCapacity": 60, "_iTabContent": [5]},
 "3": {"_iID": 3, "_iTabCapacity": 60, "_iTabContent": [4]}}
EOF
cat > "$tmp/data/config/EquipGridConfig.json" <<'EOF'
{"1": {"_iID": 1, "_iGridCategory": 1, "_kSocketOpen1": 3},
 "3": {"_iID": 3, "_iGridCategory": 1, "_kSocketOpen1": 3, "_kSocketOpen2": 3},
 "6": {"_iID": 6, "_iGridCategory": 1, "_kSocketOpen1": 3},
 "7": {"_iID": 7, "_iGridCategory": 1, "_kSocketOpen1": 3}}
EOF
cat > "$tmp/data/config/CardConfig.json" <<'EOF'
{"1": {"_iID": 1, "_iCardID": 700, "_iTier": 0, "_kBasicAttribute": [[103, 3]], "_iPower": 9},
 "2": {"_iID": 2, "_iCardID": 702, "_iTier": 0, "_kBasicAttribute": [[103, 3]], "_iPower": 9},
 "3": {"_iID": 3, "_iCardID": 703, "_iTier": 0, "_kBasicAttribute": [[103, 5]], "_iPower": 9}}
EOF
cat > "$tmp/data/config/CardUpgradeConfig.json" <<'EOF'
{"1": {"_iID": 1, "_iLevel": 0, "_iParts": 3, "_iQuality": 1, "_iPower": 0},
 "2": {"_iID": 2, "_iLevel": 0, "_iParts": 3, "_iQuality": 2, "_iPower": 0}}
EOF
cat > "$tmp/data/config/AttributeConfig.json" <<'EOF'
{"103": {"_iID": 103, "_iPreAttri": 103, "_iCalculateType": 1, "_iDataType": 0}}
EOF
cat > "$tmp/data/config/DecomposeConfig.json" <<'EOF'
{"1": {"_iID": 1, "_kAutomatic": [1], "_iType": [9]}}
EOF
cat > "$tmp/data/config/DecomposeConditionConfig.json" <<'EOF'
{"1": {"_iID": 1, "_iType": 1, "_kParam": [2, 3]}}
EOF
cat > "$tmp/data/config/BaseLvLimitConfig.json" <<'EOF'
{"10001": {"_iID": 10001, "_iDay": 1, "_iBaseLimit": 99, "_iServerLv": 1}}
EOF
cat > "$tmp/data/config/AIConfig.json" <<'EOF'
{"20000001": {"_iID": 20000001, "_iRoamDis": 500, "_iRoamTime": 2000,
              "_iViewRange": 800, "_iChaseDistance": 1800},
 "20000004": {"_iID": 20000004, "_iViewRange": 1800, "_iChaseDistance": 1800,
              "_iUnFightParam": [1800, 0]},
 "20000005": {"_iID": 20000005, "_iRoamDis": 0, "_iRoamTime": 2000,
              "_iViewRange": 0, "_iChaseDistance": 0}}
EOF
cat > "$tmp/data/config/AttriMonsterConfig.json" <<'EOF'
{"9001": {"_iID": 9001, "_kAttri": [[101, 500], [102, 10], [103, 20], [104, 5],
                                   [105, 3], [106, 2], [109, 12], [110, 8], [111, 1], [113, 140]]},
 "9002": {"_iID": 9002, "_kAttri": [[101, 60], [102, 10], [103, 5], [104, 1],
                                   [105, 3], [106, 2], [109, 12], [110, 8], [111, 1], [113, 140]]},
 "9003": {"_iID": 9003, "_kAttri": [[101, 120], [102, 10], [103, 5], [104, 1],
                                   [105, 3], [106, 2], [109, 12], [110, 8], [111, 1], [113, 140]]}}
EOF
# Player stats: the career row at level 1 gives 300 max HP, 90 max SP, 40 ATK and 30 HIT.
cat > "$tmp/data/config/JobConfig.json" <<'EOF'
{"1000": {"_iID": 1000, "_iDistanceType": 1, "_kAttri": [[113, 700], [103, 40], [109, 30]]}}
EOF
cat > "$tmp/data/config/AttriBaseLvConfig.json" <<'EOF'
{"1000001": {"_iID": 1000001, "_kAttri": [[101, 300], [102, 90]]}}
EOF
cat > "$tmp/data/config/AttributeConfig.json" <<'EOF'
{"1": {"_iID": 1, "_iPower": 1}, "2": {"_iID": 2, "_iPower": 1},
 "3": {"_iID": 3, "_iPower": 1}, "4": {"_iID": 4, "_iPower": 1},
 "5": {"_iID": 5, "_iPower": 1}, "6": {"_iID": 6, "_iPower": 1},
 "101": {"_iID": 101, "_iPreAttri": 101, "_iCalculateType": 1, "_iDataType": 0, "_iPower": 2},
 "102": {"_iID": 102, "_iPreAttri": 102, "_iCalculateType": 1, "_iDataType": 0},
 "103": {"_iID": 103, "_iPreAttri": 103, "_iCalculateType": 1, "_iDataType": 0},
 "109": {"_iID": 109, "_iPreAttri": 109, "_iCalculateType": 1, "_iDataType": 0},
 "113": {"_iID": 113, "_iPreAttri": 113, "_iCalculateType": 1, "_iDataType": 0},
 "115": {"_iID": 115, "_iPreAttri": 115, "_iCalculateType": 1, "_iDataType": 0}}
EOF
cat > "$tmp/data/config/FunctionConfig.json" <<'EOF'
{"1": {"_iID": 1, "_kOpenCondition": 1}, "2": {"_iID": 2, "_kOpenCondition": 2}}
EOF
cat > "$tmp/data/config/LC_ConditionList.json" <<'EOF'
{"1": {"_iID": 1, "m_kSubConditionList": [{"m_kData": [1002, 1]}]},
 "2": {"_iID": 2, "m_kSubConditionList": [{"m_kData": [1002, 2]}]},
 "3": {"_iID": 3, "m_kSubConditionList": []}}
EOF
# Level and stat-point tables: level 1 starts with 48 points, each step to 2..6 costs 1,
# and 100 Base EXP leaves level 1 (the kill reward pays 120).
cat > "$tmp/data/config/BaseLvConfig.json" <<'EOF'
{"1": {"_iID": 1, "_iBaseExp": 100, "_iStatusPoint": 0, "_iPower": 120},
 "2": {"_iID": 2, "_iBaseExp": 100, "_iStatusPoint": 3, "_iPower": 240}}
EOF
cat > "$tmp/data/config/BasePointConfig.json" <<'EOF'
{"2": {"_iID": 2, "_iStatusPoint": 1},
 "3": {"_iID": 3, "_iStatusPoint": 1},
 "4": {"_iID": 4, "_iStatusPoint": 1},
 "5": {"_iID": 5, "_iStatusPoint": 1},
 "6": {"_iID": 6, "_iStatusPoint": 1}}
EOF
cat > "$tmp/data/config/JobLvConfig.json" <<'EOF'
{"101": {"_iID": 101, "_iMaxJobLv": 2, "_iJobeExp": 20},
 "102": {"_iID": 102, "_iMaxJobLv": 2, "_iJobeExp": 20}}
EOF
# The novice's basic attack: a 30 m reach so the observer can hit a roamer, one hit
# killing the 60 HP test monster (40 ATK x 2.0 against DEF 3).
cat > "$tmp/data/config/SkillConfig.json" <<'EOF'
{"5003301": {"_iID": 5003301, "_iIsNormalAtk": 1, "_iBasicType": 1, "_iDmgType": 1,
             "_iDistanceMax": 3000, "_iCD": 1000, "_iActionTime": 500,
             "_iSkillHit": 10000, "_kDamageParam1": [20000], "_iScriptShow": 700002},
 "5003401": {"_iID": 5003401, "_iSkillID": 50034, "_iBasicType": 1, "_iDmgType": 2,
             "_iDistanceMax": 3000, "_iCD": 1000, "_iActionTime": 300,
             "_iSkillHit": 10000, "_kDamageParam1": [15000], "_iScriptShow": 700002,
             "_kCost": [[1, 2001, 0, 5]]},
 "5003501": {"_iID": 5003501, "_iSkillID": 50035, "_iBasicType": 1, "_iDmgType": 3,
             "_iDistanceMax": 3000, "_iCD": 1000, "_iActionTime": 300,
             "_kDamageParam1": [3000], "_kDamageParam2": [20], "_iScriptShow": 700002},
 "5003901": {"_iID": 5003901, "_iSkillID": 50039, "_iBasicType": 1, "_iDmgType": 3,
             "_iRangeType": 2, "_iRelease": 2, "_iDistanceMax": 3000,
             "_iTargetMax": 3, "_iCD": 1000, "_iActionTime": 300,
             "_iSkillHit": 10000, "_kDamageParam1": [3000], "_kDamageParam2": [20],
             "_kRange": [1000], "_iScriptShow": 700002},
 "5003601": {"_iID": 5003601, "_iSkillID": 50036, "_iBasicType": 1, "_iDmgType": 2,
             "_iRangeType": 2, "_iRelease": 2, "_iDistanceMax": 3000,
             "_kRange": [2000], "_iTargetMax": 8, "_iCD": 1000, "_iActionTime": 300,
             "_iSkillHit": 10000, "_kDamageParam1": [20000], "_iScriptShow": 700002},
 "5003701": {"_iID": 5003701, "_iSkillID": 50037, "_iBasicType": 1, "_iRelease": 1,
             "_iDistanceMax": 300, "_iCD": 5000, "_iActionTime": 300,
             "_iScriptShow": 700002,
             "_kBuff1": [[9104, 10000, 2500], [9101, 10000, 10000], [9102, 10000, 10000]]},
 "5003702": {"_iID": 5003702, "_iSkillID": 50037, "_iBasicType": 1, "_iRelease": 1,
             "_iDistanceMax": 300, "_iCD": 5000, "_iActionTime": 300,
             "_iScriptShow": 700002, "_kBuff1": [[9104, 10000, 2500]]},
 "5003703": {"_iID": 5003703, "_iSkillID": 50037, "_iBasicType": 1, "_iRelease": 1,
             "_iDistanceMax": 300, "_iCD": 5000, "_iActionTime": 300,
             "_iScriptShow": 700002, "_kBuff1": [[9104, 10000, 2500], [9105, 10000, 2500]]},
 "5003704": {"_iID": 5003704, "_iSkillID": 50037, "_iBasicType": 1, "_iRelease": 1,
             "_iDistanceMax": 300, "_iCD": 5000, "_iActionTime": 300,
             "_iScriptShow": 700002, "_kBuff1": [[9301, 10000, 10000]]},
 "5003705": {"_iID": 5003705, "_iSkillID": 50037, "_iBasicType": 1, "_iRelease": 1,
             "_iDistanceMax": 300, "_iCD": 5000, "_iActionTime": 300,
             "_iScriptShow": 700002, "_kBuff1": [[9106, 10000, 1500]]},
 "5003706": {"_iID": 5003706, "_iSkillID": 50037, "_iBasicType": 1, "_iRelease": 1,
             "_iDistanceMax": 300, "_iCD": 5000, "_iActionTime": 300,
             "_iScriptShow": 700002, "_kBuff1": [[9107, 10000, 10000]]},
 "5003707": {"_iID": 5003707, "_iSkillID": 50037, "_iBasicType": 1, "_iRelease": 2,
             "_iDistanceMax": 10000, "_iCD": 5000, "_iActionTime": 300,
             "_iScriptShow": 700002, "_kBuff2": [[1162101, 10000, 6000]]},
 "5003801": {"_iID": 5003801, "_iSkillID": 50038, "_iBasicType": 1, "_iRelease": 1,
             "_iDistanceMax": 3000, "_iCD": 1000, "_iActionTime": 300,
             "_iScriptShow": 700002,
             "_kBuff2": [[9201, 10000, 10000]]},
 "5003911": {"_iID": 5003911, "_iSkillID": 50039, "_iBasicType": 1, "_iDmgType": 2,
             "_iDistanceMax": 3000, "_iCD": 10000, "_iActionTime": 300,
             "_iSkillHit": 10000, "_kDamageParam1": [10000], "_iScriptShow": 700002,
             "_kScriptLogic": "Test_Aoe1"},
 "5003912": {"_iID": 5003912, "_iSkillID": 50039, "_iBasicType": 1, "_iDmgType": 2,
             "_iDistanceMax": 3000, "_iCD": 10000, "_iActionTime": 300,
             "_iSkillHit": 10000, "_kDamageParam1": [10000], "_iScriptShow": 700002,
             "_kScriptLogic": "Test_Aoe2"},
 "5003913": {"_iID": 5003913, "_iSkillID": 50039, "_iBasicType": 1, "_iDmgType": 2,
             "_iDistanceMax": 3000, "_iCD": 10000, "_iActionTime": 300,
             "_iSkillHit": 10000, "_kDamageParam1": [10000], "_iScriptShow": 700002,
             "_kScriptLogic": "Test_Aoe3"}}
EOF
cat > "$tmp/data/config/BuffConfig.json" <<'EOF'
{"9101": {"_iID": 9101, "_iBuffID": 9101, "_iTime": 10000, "_iMaxStack": 1,
          "_kChangeAttri": [[105, 12]]},
 "9102": {"_iID": 9102, "_iBuffID": 9102, "_iTime": 10000, "_iMaxStack": 1,
          "_kBuffCategory": [30], "_kDamageFormulaExtra": ["T_AXadd0_etc"],
          "_kDamageParamExtra": [[0, 2000, 101, 3]]},
 "9103": {"_iID": 9103, "_iBuffID": 9103, "_iTime": 10000, "_iMaxStack": 1,
          "_kChangeAttri": [[105, 4]]},
 "9104": {"_iID": 9104, "_iBuffID": 9104, "_iType": 2, "_iTime": 2500,
          "_iMaxStack": 1, "_iDmgType": 2, "_iEleType": 1, "_kData1": [1000],
          "_kDamageFormulaExtra": ["T_Xplus1_Xplus2_Xisbuff"],
          "_kDamageParamExtra": [[0.5, 0, 0]]},
 "9105": {"_iID": 9105, "_iBuffID": 9105, "_iTime": 2500,
          "_iMaxStack": 1, "_kDamageFormulaExtra": ["T_AXaddBadd3_etc"],
          "_kDamageParamExtra": [[0, 0, 1, 2]]},
 "9106": {"_iID": 9106, "_iBuffID": 9016, "_iType": 2, "_iTime": 1500,
          "_iMaxStack": 1, "_iDeadClear": 1},
 "9107": {"_iID": 9107, "_iBuffID": 9020, "_iType": 2, "_iTime": 10000,
          "_iMaxStack": 1, "_iDeadClear": 1, "_kLogicData": [9108, 2000]},
 "9108": {"_iID": 9108, "_iBuffID": 9108, "_iTime": 2000,
          "_iMaxStack": 1, "_kChangeAttri": [[113, -40]]},
 "901601": {"_iID": 901601, "_iBuffID": 9016, "_iType": 2, "_iTime": 1000,
            "_iMaxStack": 1, "_kBuffCategory": [13, 37]},
 "1162001": {"_iID": 1162001, "_iBuffID": 11620, "_iTime": 6000,
             "_iMaxStack": 1, "_kLogicData": [1162101]},
 "1162101": {"_iID": 1162101, "_iBuffID": 9016, "_iType": 2, "_iTime": 3000,
             "_iMaxStack": 5, "_iStackType": 2, "_kChangeAttri": [[113, -40]]},
 "9301": {"_iID": 9301, "_iBuffID": 9301, "_iTime": 10000,
          "_iMaxStack": 1, "_kLogicData": [9302]},
 "9302": {"_iID": 9302, "_iBuffID": 9302, "_iTime": 10000,
          "_iMaxStack": 1, "_kChangeAttri": [[105, 4]]},
 "9201": {"_iID": 9201, "_iBuffID": 9201, "_iType": 2, "_iTime": 10000,
          "_iMaxStack": 1, "_kBuffCategory": [14], "_kChangeAttri": [[105, 12], [113, -40]]}}
EOF
cat > "$tmp/data/config/HaloConfig.json" <<'EOF'
{"9301": {"_iID": 9301, "_iRadius": 1000, "_iTickTime": 500,
          "_iTargetMax": 3, "_iTargetType": 1, "_iExtraTarget": [1]},
 "1162001": {"_iID": 1162001, "_iRadius": 500, "_iTickTime": 200,
             "_iTargetMax": 1, "_iTargetType": 2}}
EOF
cat > "$tmp/data/config/SpecialStatusConfig.json" <<'EOF'
{"18": {"_iID": 18, "_kForbidden": [3, 4, 5, 12], "_iStaggerType": 1},
 "11": {"_iID": 11, "_kForbidden": [3, 5, 12], "_iStaggerType": 2}}
EOF
cat > "$tmp/data/skills/skill_700002.json" <<'EOF'
{"700002": {"m_kAtkPoints": [0.2], "m_kSelectInfo": [{"m_kSelectType": 3}]}}
EOF
cat > "$tmp/data/config/MapConfig.json" <<'EOF'
{"10111": {"_iID": 10111, "_kName": [1], "_kResSceneEditorName": "south_gate_e2e", "_iFly": 1},
 "20222": {"_iID": 20222, "_kName": [1], "_kResSceneEditorName": "butterfly_e2e", "_iFly": 1}}
EOF
cat > "$tmp/data/sceneeditor/south_gate_e2e.json" <<'EOF'
{
  "m_kBornPoints": [
    {"isDefault": true, "position": {"x": 156.0, "y": 0.0, "z": 192.0}, "direction": 0.0}
  ],
  "kNpcList": {
    "0": {"NpcTag": 2, "IsServerNpc": true, "NpcId": 7010001,
          "x": 160.0, "y": 0.0, "z": 190.0, "FaceDirection": 90.0, "Id": 1}
  },
  "m_kWorldMonsterSpawnPoints": {
    "1": {"Id": 1, "monsterGroupId": 9, "m_kConfigIds": [150001],
          "position": {"x": 200.0, "y": 0.0, "z": 210.0}, "direction": 270.0},
    "2": {"Id": 2, "monsterGroupId": 10, "m_kConfigIds": [150002],
          "position": {"x": 168.0, "y": 0.0, "z": 192.0}, "direction": 135.0},
    "3": {"Id": 3, "monsterGroupId": 11, "m_kConfigIds": [150003],
          "position": {"x": 170.0, "y": 0.0, "z": 195.0}, "direction": 180.0},
    "4": {"Id": 4, "monsterGroupId": 12, "m_kConfigIds": [150003],
          "position": {"x": 172.0, "y": 0.0, "z": 196.0}, "direction": 180.0},
    "5": {"Id": 5, "monsterGroupId": 13, "m_kConfigIds": [150010],
          "position": {"x": 178.0, "y": 0.0, "z": 202.0}, "direction": 180.0},
    "6": {"Id": 6, "monsterGroupId": 14, "m_kConfigIds": [150004],
          "position": {"x": 165.0, "y": 0.0, "z": 193.0}, "direction": 180.0},
    "7": {"Id": 7, "monsterGroupId": 15, "m_iRefreshId": 1, "useRefreshInfo": true,
          "position": {"x": 157.0, "y": 0.0, "z": 193.0}, "direction": 180.0}
  },
  "m_kWorldMonsterSpawnGroups": {
    "9": {"Id": 9, "m_bUseMaxMinRefreshId": false,
          "genNumberRandomRange": {"x": 1.0}, "reSpawnTime": {"x": 7.0}},
    "10": {"Id": 10, "m_bUseMaxMinRefreshId": false,
           "genNumberRandomRange": {"x": 1.0}, "reSpawnTime": {"x": 7.0}},
    "11": {"Id": 11, "m_bUseMaxMinRefreshId": false,
           "genNumberRandomRange": {"x": 1.0}, "reSpawnTime": {"x": 2.0}},
    "12": {"Id": 12, "m_bUseMaxMinRefreshId": false,
           "genNumberRandomRange": {"x": 1.0}, "reSpawnTime": {"x": 7.0}},
    "13": {"Id": 13, "m_bUseMaxMinRefreshId": false,
           "genNumberRandomRange": {"x": 1.0}, "reSpawnTime": {"x": 7.0}},
    "14": {"Id": 14, "m_bUseMaxMinRefreshId": false,
           "genNumberRandomRange": {"x": 1.0}, "reSpawnTime": {"x": 7.0}},
    "15": {"Id": 15, "useRefreshInfo": true, "m_iRefreshId": 1}
  }
}
EOF
cat > "$tmp/data/sceneeditor/butterfly_e2e.json" <<'EOF'
{
  "m_kBornPoints": [
    {"isDefault": true, "position": {"x": 400.0, "y": 0.0, "z": 500.0}, "direction": 0.0}
  ],
  "kNpcList": {
    "0": {"NpcTag": 28, "NpcId": 7010001, "IsKaPuLaPos": true,
          "x": 401.0, "y": 0.0, "z": 501.0, "eulerAnglesY": 90.0}
  }
}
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
name = "E2E"

[accounts]
allow_registration = true
max_roles = 6
# The smoke suite intentionally performs more than twenty logins in one minute.
login_attempts_per_minute = 100

[world]
# The first wing role disconnects before this interval; the periodic case below
# restarts with the production default of five seconds.
position_save_seconds = 30
# Legacy smoke scenarios expect immediate disconnect cleanup.
reconnect_grace_seconds = 0
EOF

RUST_LOG="${RUST_LOG:-info}" ./target/debug/prontera-server --config "$tmp/prontera.toml" &
server_pid=$!

for _ in $(seq 1 100); do
  if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then
    break
  fi
  if ! kill -0 "$server_pid" 2>/dev/null; then
    echo "server exited during startup" >&2
    exit 1
  fi
  sleep 0.1
done
curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null
# Inspect the live WAL database read-only: a read-write Python SQLite connection may
# checkpoint and unlink the WAL on close while the server still holds it open.
python3 -I - "$tmp/data/prontera.db" > "$tmp/server-open-time" <<'PY'
import sqlite3
import sys

conn = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
row = conn.execute(
    "SELECT value FROM server_state WHERE key='server_open_time_secs'"
).fetchone()
assert row is not None and int(row[0]) > 0, row
print(row[0])
PY

RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-$$" \
  --credential "e2e-password" \
  --create-role "$role" \
  --expect-max-hp 300 \
  --expect-mvp-bank 5,3,3,3 \
  --expect-afk \
  --expect-life-forge \
  --expect-gathering \
  --expect-life-title \
  --expect-rift-tracker \
  --expect-casual-profile \
  --expect-walk-refused \
  --expect-npc "E2E Guide" --stay-seconds 5 2>&1 | tee "$tmp/bot.log"

grep -q "self max hp: 300" "$tmp/bot.log"
grep -q "walk refused: teleported back" "$tmp/bot.log"
grep -q "MVP bank verified: join=5 team=3 first=3 last=3" "$tmp/bot.log"
grep -q "Bonus Time verified:" "$tmp/bot.log"
grep -q "Life forge verified:" "$tmp/bot.log"
grep -q "Gathering verified:" "$tmp/bot.log"
grep -q "Life title verified:" "$tmp/bot.log"
grep -q "Rift tracker verified:" "$tmp/bot.log"
grep -q "Mock Battle profile verified: mmr=1000" "$tmp/bot.log"
grep -q "npc visible: E2E Guide" "$tmp/bot.log"

RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-monster-$$" \
  --credential "e2e-password" \
  --create-role MonsterWatch \
  --expect-template 150001 --stay-seconds 5 2>&1 | tee "$tmp/bot-monster.log"

grep -q "monster visible: 150001" "$tmp/bot-monster.log"

# Roam AI: AIConfig 20000001 walks the monster around its home point while a player is in
# the scene (the observer only sees 31081 walks). Aggro: the second spawn point puts
# 20000004's monster 12 m from the born point, inside its 18 m view range. The observer
# walks to x=164 after loading, four metres from its home, so the chase is observable even
# when earlier observers left the monster returning home. Its template tells that walk
# apart from the roamer's (--expect-monster-chase).
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-roam-$$" \
  --credential "e2e-password" \
  --create-role RoamWatch \
  --walk-x 164 \
  --stay-seconds 10 --expect-monster-move --expect-monster-chase 150002 \
  --expect-hit 2>&1 | tee "$tmp/bot-roam.log"

grep -q "monster movement seen:" "$tmp/bot-roam.log"
grep -q "monster chase seen: template=150002" "$tmp/bot-roam.log"
grep -q "hit taken: damage=" "$tmp/bot-roam.log"

# Combat: a damaging skill (5003401, 5 SP) hits first, then the player's basic attack
# (31102) kills the 60 HP roamer at spawn point 3 in one hit; the corpse leaves after
# _iBodyRemainTime (500 ms) and the group spawns a replacement at its point after the 2 s
# respawn time (--attack-monster, --cast-skill).
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-attack-$$" \
  --credential "e2e-password" \
  --create-role AttackWatch \
  --attack-monster 150003 --attack-skill 5003301 --cast-skill 5003401 \
  --expect-item 501 --expect-currency 7 --sort-bag 1 --stay-seconds 8 2>&1 \
  | tee "$tmp/bot-attack.log"

grep -q "skill cast: skill=5003401 result=0 sp=85" "$tmp/bot-attack.log"
grep -q "monster killed: template=150003" "$tmp/bot-attack.log"
grep -q "monster respawned: template=150003" "$tmp/bot-attack.log"
grep -q "kill reward: exp=120 job=12 level=2 exp_now=20" "$tmp/bot-attack.log"
grep -q "functions open: count=2" "$tmp/bot-attack.log"
grep -q "player power: normal=240 season=0 history=240" "$tmp/bot-attack.log"
grep -q "bag item: entry=501 stack=2" "$tmp/bot-attack.log"
grep -q "bag currency: entry=7 amount=50" "$tmp/bot-attack.log"
grep -q "bag sorted: pack=1 count=9" "$tmp/bot-attack.log"

# Boss phase opener: the 120 HP fixture survives the first 80 damage hit at 40%,
# then publishes exactly one phase-1 opener on the following AI tick.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-boss-opener-$$" \
  --credential "e2e-password" \
  --create-role BossOpenerWatch \
  --attack-monster 150004 --attack-skill 5003301 \
  --boss-opener-skill 5003912 --boss-opener-message 31100 \
  --stay-seconds 3 2>&1 | tee "$tmp/bot-boss-opener.log"
grep -q "boss phase opener: message=31100 .*skill_id=5003912" "$tmp/bot-boss-opener.log"
grep -q "boss opener observed: skill=5003912 count=1" "$tmp/bot-boss-opener.log"

# The same role logs in again: its bag kept the 501 stack, and using one unit (31323) is
# accepted, synced with 5009 and leaves one unit behind (--use-item).
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-attack-$$" \
  --credential "e2e-password" \
  --create-role UseWatch --use-item 501 --expect-item-buff 9103 \
  --appraise-item 601 --equip-item 601 --equip-hp-gain 50 \
  --stay-seconds 8 2>&1 | tee "$tmp/bot-use.log"

grep -q "item used: entry=501 result=0" "$tmp/bot-use.log"
grep -q "item buff applied: entry=501 config=9103" "$tmp/bot-use.log"
grep -q "equipment appraised: entry=601 guid=[0-9][0-9]* result=0 score=100" "$tmp/bot-use.log"
grep -q "equipped: entry=601 pos=3 score=100" "$tmp/bot-use.log"
grep -q "player power: normal=370 season=0 history=370" "$tmp/bot-use.log"

# 31327 consumes the remaining 501 stack and returns two currency. The reply is sent only
# after the bag/currency transaction commits; the following 5009 must carry both changes.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-attack-$$" \
  --credential "e2e-password" \
  --create-role DecomposeWatch --decompose-item 501 --decompose-return 7=52 \
  2>&1 | tee "$tmp/bot-decompose.log"
grep -q "item decomposed: entry=501 guid=[0-9][0-9]* count=1 result=0" "$tmp/bot-decompose.log"

# 31329 sets protection rather than toggling it. A lock-only run verifies both the locked
# and unlocked 5009 snapshots; a second role keeps its lock and must refuse 31327 with 3357.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-lock-$$" \
  --credential "e2e-password" \
  --create-role LockWatch --attack-monster 150003 --lock-item 501 \
  2>&1 | tee "$tmp/bot-lock.log"
grep -q "item decompose protection: entry=501 guid=[0-9][0-9]* locked=false" "$tmp/bot-lock.log"

RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-locked-$$" \
  --credential "e2e-password" \
  --create-role LockedWatch --attack-monster 150003 --lock-item 501 \
  --decompose-item 501 --expect-locked-decompose 2>&1 | tee "$tmp/bot-locked-decompose.log"
grep -q "item decompose protection: entry=501 guid=[0-9][0-9]* locked=true" "$tmp/bot-locked-decompose.log"
grep -q "item decompose locked: entry=501 guid=[0-9][0-9]* count=[0-9][0-9]* result=3357" "$tmp/bot-locked-decompose.log"

# 31328 validates and replaces one tab; 5009 field 80 carries the saved protobuf before
# the reply. The saved quality filter then applies once to newly killed loot: both 501
# units become four currency and 31330 names the source and returns.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-auto-$$" \
  --credential "e2e-password" \
  --create-role AutoWatch --attack-monster 150003 \
  --auto-decompose-tab 1 --auto-decompose-option 1=2 \
  --expect-auto-decompose --stay-seconds 8 2>&1 | tee "$tmp/bot-auto-loot.log"
grep -q "auto-decompose setting: tab=1 result=0" "$tmp/bot-auto-loot.log"
grep -q "item auto decomposed: entry=501 count=2 result=0" "$tmp/bot-auto-loot.log"

# A kill drops a Fly Wing (602). Using it consumes the item and moves the role to one of
# the map's authored/spawn spots through a server ForceTeleport.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-wing-$$" \
  --credential "e2e-password" \
  --create-role WingWatch --attack-monster 150003 --use-item 602 --expect-teleport \
  --stay-seconds 8 2>&1 | tee "$tmp/bot-wing.log"
grep -q "item used: entry=602 result=0" "$tmp/bot-wing.log"
grep -q "item teleported: entry=602" "$tmp/bot-wing.log"

# Butterfly Wing (604) spends the item, switches to map 20222's flagged Kafra arrival,
# and completes the normal 30005 scene-load handshake there.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-butterfly-$$" \
  --credential "e2e-password" \
  --create-role ButterflyWatch --attack-monster 150003 --use-item 604 --use-item-map 20222 \
  --stay-seconds 8 2>&1 | tee "$tmp/bot-butterfly.log"
grep -q "item used: entry=604 result=0" "$tmp/bot-butterfly.log"
grep -q "item map switched: entry=604 scene=20222" "$tmp/bot-butterfly.log"

# Disconnect saves the complete destination tuple before role reselection.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-butterfly-$$" --credential "e2e-password" \
  --expect-scene 20222 --stay-seconds 1 2>&1 | tee "$tmp/bot-butterfly-reselect.log"
e2e_log_matches "$tmp/bot-butterfly-reselect.log" "role selected.*scene=20222"

# Award boxes: 605 rolls its fixed currency grant, while 606 requires a one-based
# selfChooseGift option whose units equal the consumed count.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-box-$$" \
  --credential "e2e-password" \
  --create-role BoxWatch --attack-monster 150003 --use-item 605 --expect-currency 7 \
  --stay-seconds 8 2>&1 | tee "$tmp/bot-box.log"
grep -q "item used: entry=605 result=0" "$tmp/bot-box.log"
grep -q "item reward: entry=605 manifest=5 goods=7x5" "$tmp/bot-box.log"
grep -q "bag currency: entry=7 amount=55" "$tmp/bot-box.log"
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-choice-box-$$" \
  --credential "e2e-password" \
  --create-role ChoiceBoxWatch --attack-monster 150003 --use-item 606 \
  --use-item-choice 1=1 --expect-currency 7 --stay-seconds 8 2>&1 | tee "$tmp/bot-choice-box.log"
grep -q "item used: entry=606 result=0" "$tmp/bot-choice-box.log"
grep -q "item reward: entry=606 manifest=2 goods=501x4" "$tmp/bot-choice-box.log"
grep -q "bag currency: entry=7 amount=50" "$tmp/bot-choice-box.log"

# Base-EXP boxes (607 plain, 608 mixed, 609 self-choice). The setup kill already paid
# 120 Base EXP/12 job EXP; two units of 608 add 240/24 before the job cap is applied.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "e2e-exp-box-$$" \
  --credential "e2e-password" --create-role ExpBoxWatch --attack-monster 150003 \
  --use-item 607 --expect-item-reward --stay-seconds 8 2>&1 | tee "$tmp/bot-exp-box.log"
grep -q "item used: entry=607 result=0" "$tmp/bot-exp-box.log"
grep -q "item reward: entry=607 manifest=5 goods=100x120" "$tmp/bot-exp-box.log"
grep -q "item progress: level=3 exp=40 job_level=2 job_exp=4" "$tmp/bot-exp-box.log"
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "e2e-mixed-exp-box-$$" \
  --credential "e2e-password" --create-role MixedExpBoxWatch --attack-monster 150003 \
  --use-item 608 --use-item-count 2 --expect-item-reward --expect-currency 7 --stay-seconds 8 2>&1 | tee "$tmp/bot-mixed-exp-box.log"
grep -q "item used: entry=608 result=0" "$tmp/bot-mixed-exp-box.log"
grep -q "item reward: entry=608 manifest=5 goods=7x10,100x240,501x8" "$tmp/bot-mixed-exp-box.log"
grep -q "item progress: level=3 exp=160 job_level=2 job_exp=16" "$tmp/bot-mixed-exp-box.log"
grep -q "bag currency: entry=7 amount=60" "$tmp/bot-mixed-exp-box.log"
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "e2e-choice-exp-box-$$" \
  --credential "e2e-password" --create-role ChoiceExpWatch --attack-monster 150003 \
  --use-item 609 --use-item-choice 1=1 --expect-item-reward --stay-seconds 8 2>&1 | tee "$tmp/bot-choice-exp-box.log"
grep -q "item used: entry=609 result=0" "$tmp/bot-choice-exp-box.log"
grep -q "item reward: entry=609 manifest=2 goods=100x120" "$tmp/bot-choice-exp-box.log"
grep -q "item progress: level=3 exp=40 job_level=2 job_exp=4" "$tmp/bot-choice-exp-box.log"

# 31326 spends one 501 and ten currency to make a 603; the client cost map must match the
# authoritative ItemConfig._kCombine recipe and the output arrives in the committed 5009.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-combine-$$" \
  --credential "e2e-password" \
  --create-role CombineWatch --attack-monster 150003 \
  --combine-item 603 --combine-count 1 --combine-cost 501=1 --combine-cost 7=10 \
  --expect-item 603 --stay-seconds 8 2>&1 | tee "$tmp/bot-combine.log"
grep -q "item combined: entry=603 count=1 stack=1" "$tmp/bot-combine.log"

# The worn grid-3 item accepts strengthen/refine. Both replies precede the full 5007, the
# grid attributes feed 31008, and the two power components raise the total from 370 to 510.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-attack-$$" \
  --credential "e2e-password" \
  --strengthen-grid 3 --strengthen-num 1 --refine-grid 3 \
  --expect-mvp-bank 5,3,3,3 \
  --expect-afk \
  --expect-life-forge \
  --stay-seconds 5 2>&1 | tee "$tmp/bot-upgrade.log"

grep -q "strengthened: grid=3 level=1 effect=1" "$tmp/bot-upgrade.log"
grep -q "refined: grid=3 level=1 effect=1 luck=0" "$tmp/bot-upgrade.log"
grep -q "player power: normal=510 season=0 history=510" "$tmp/bot-upgrade.log"
grep -q "MVP bank verified: join=5 team=3 first=3 last=3" "$tmp/bot-upgrade.log"
grep -q "Bonus Time verified:" "$tmp/bot-upgrade.log"
grep -q "Life forge verified:" "$tmp/bot-upgrade.log"

# A fresh role casts the buff-only skill 5003701 on itself: 9104 is a periodic damage tick,
# 9101 adds attributes, and 9102 is a 20% Max HP shield (60 at 300 HP). The aggressive monster
# at spawn point 2 walks over and its hit is absorbed by the shield first
# (--expect-shield-hit), while 31048 carries the live shield as property 2003. The periodic
# tick is absorbed too, proving a shield-only 31101 still reaches the client.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-buff-$$" \
  --credential "e2e-password" \
  --create-role BuffWatch \
  --expect-max-hp 300 \
  --buff-skill 5003701 --expect-shield-hit --expect-periodic-damage --stay-seconds 8 2>&1 | tee "$tmp/bot-buff.log"

grep -q "self max hp: 300" "$tmp/bot-buff.log"
grep -q "buff applied: skill=5003701 config=9102" "$tmp/bot-buff.log"
grep -q "buff shield: 2003=60" "$tmp/bot-buff.log"
grep -Eq "shield absorbed: [1-9]" "$tmp/bot-buff.log"
grep -Eq "periodic damage: skill=5003701 hp=0 shield=[1-9][0-9]*" "$tmp/bot-buff.log"

# A fresh role applies periodic damage and healing to itself. Damage lands every 0.5 s;
# the following heal tick restores the missing HP, so both paths are checked on the wire.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-periodic-$$" \
  --credential "e2e-password" \
  --create-role PeriodicWatch --buff-skill 5003703 --expect-periodic-damage \
  --expect-periodic-heal --stay-seconds 3 2>&1 | tee "$tmp/bot-periodic.log"
grep -q "buff applied: skill=5003703 config=9105" "$tmp/bot-periodic.log"
grep -Eq "periodic damage: skill=5003703 hp=[1-9][0-9]*" "$tmp/bot-periodic.log"
grep -Eq "periodic heal: skill=5003703 amount=[1-9][0-9]*" "$tmp/bot-periodic.log"

# A carried halo applies its _kLogicData buff to itself on the first 500 ms cadence.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-halo-$$" \
  --credential "e2e-password" \
  --create-role HaloWatch --buff-skill 5003704 --expect-halo-buff 9302 --stay-seconds 2 \
  2>&1 | tee "$tmp/bot-halo.log"
grep -q "buff applied: skill=5003704 config=9302" "$tmp/bot-halo.log"

# King's Grace orbit 1162001 adds a Slow pile every 200 ms; the fifth pile is removed
# and replaced by a one-second Stun under the same carrier source.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-grace-$$" \
  --credential "e2e-password" \
  --create-role GraceWatch --buff-skill 5003707 --attack-monster 150003 \
  --expect-monster-buff 1162101 --expect-monster-speed 100 --expect-monster-stun \
  --stay-seconds 5 2>&1 | tee "$tmp/bot-grace.log"
grep -q "monster debuff applied: skill=5003707 config=1162101 speed=100" "$tmp/bot-grace.log"
grep -q "monster King's Grace stun seen: state=18" "$tmp/bot-grace.log"

# A self-applied stun publishes the same status/forbid/stagger masks as a monster control;
# the later expiry push clears them again. The row also marks itself for death cleanup.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-control-$$" \
  --credential "e2e-password" \
  --create-role ControlWatch --buff-skill 5003705 --expect-control-state 18 \
  --expect-control-refusal --expect-control-cleared --stay-seconds 3 2>&1 | tee "$tmp/bot-control.log"
grep -q "player control: state=18 mask=0x20000 forbidden=0x81c stagger=0x2" "$tmp/bot-control.log"
grep -q "player control cast refused: result=3004" "$tmp/bot-control.log"
grep -q "player control cleared: state=18" "$tmp/bot-control.log"

# Freeze breaks on the first positive HP hit, before its 10 s expiry, and leaves the
# source-owned slow from _kLogicData. The state-clear packet proves the hit-break path.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-break-$$" \
  --credential "e2e-password" \
  --create-role BreakWatch --buff-skill 5003706 --expect-control-state 11 \
  --expect-control-cleared --expect-hit --stay-seconds 8 2>&1 | tee "$tmp/bot-break.log"
grep -q "player control: state=11 mask=0x400 forbidden=0x814 stagger=0x4" "$tmp/bot-break.log"
grep -q "player control cleared: state=11" "$tmp/bot-break.log"
grep -q "buff applied: skill=5003706 config=9108" "$tmp/bot-break.log"

# An area skill (5003601, _iRangeType 2 / _iRelease 2, a 20 m circle around the caster):
# its 31101 carries several damaged monsters at once.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-area-$$" \
  --credential "e2e-password" \
  --create-role AreaWatch \
  --attack-monster 150003 --cast-skill 5003601 --expect-skill-targets 2 \
  --stay-seconds 8 2>&1 | tee "$tmp/bot-area.log"

grep -q "skill hit targets: skill=5003601 count=" "$tmp/bot-area.log"

# A pure `_kBuff2` cast (no damage tuple) puts 9201 on the 500 HP roamer. Its -40 speed
# and +12 DEF reach the monster through 31104/31048 before the normal attack follows.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-debuff-$$" \
  --credential "e2e-password" \
  --create-role DebuffWatch \
  --expect-template 150003 --attack-monster 150003 --attack-skill 5003301 \
  --buff-skill 5003801 --expect-monster-buff 9201 --expect-monster-speed 100 \
  --stay-seconds 8 2>&1 | tee "$tmp/bot-debuff.log"

grep -q "monster debuff applied: skill=5003801 config=9201 speed=100" "$tmp/bot-debuff.log"

# A recovery skill (5003501, _iDmgType 3) cast on the role itself: accepted reply, a 31101
# DamageType.Heal entry and the HP publication.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-heal-$$" \
  --credential "e2e-password" \
  --create-role HealWatch \
  --heal-skill 5003501 --stay-seconds 3 2>&1 | tee "$tmp/bot-heal.log"

grep -q "skill healed: skill=5003501 amount=" "$tmp/bot-heal.log"

# A release-2 recovery row selects the caster and nearby players inside _kRange rather
# than refusing as an unsupported area. At full HP its green hit reports zero.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-area-heal-$$" \
  --credential "e2e-password" \
  --create-role AreaHealWatch \
  --heal-skill 5003901 --stay-seconds 3 2>&1 | tee "$tmp/bot-area-heal.log"

grep -q "skill healed: skill=5003901 amount=0" "$tmp/bot-area-heal.log"

# Stat allocation: 31500 puts five points into STR and three into AGI (power +8), the reply carries the
# plan, 5067 syncs the saved plans and 31008 publishes the recomputed attributes
# (--allocate-stats). 31504 then switches to the empty plan 1 and 31505 renames it.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-stats-$$" \
  --credential "e2e-password" \
  --create-role StatsWatch \
  --allocate-stats "1:6,2:4" --switch-stat-plan 1 --rename-stat-plan "Farming" \
  --stay-seconds 6 2>&1 | tee "$tmp/bot-stats.log"

grep -q "stats allocated: plan=0 used=8 free=40" "$tmp/bot-stats.log"
grep -q "player power: normal=120 season=0 history=128" "$tmp/bot-stats.log"
grep -q "stats switched: plan=1 used=0 free=48" "$tmp/bot-stats.log"
grep -q "stat plan renamed: plan=1 name=Farming" "$tmp/bot-stats.log"
grep -q "role base: level=1 exp=0 job=1" "$tmp/bot-stats.log"

# Re-enter the same role and allocate on its now-active plan 1. This proves the active
# allocated-stat power term independently of the later switch back to an empty plan above.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-stats-$$" \
  --credential "e2e-password" \
  --allocate-stats "1:6,2:4" --stat-plan 1 --stay-seconds 3 2>&1 | tee "$tmp/bot-stats-power.log"

grep -q "stats allocated: plan=1 used=8 free=40" "$tmp/bot-stats-power.log"
grep -q "player power: normal=128 season=0 history=128" "$tmp/bot-stats-power.log"

# 31415 enchants an appraised bag copy of the level-1 gear 620 with scroll 621
# (ItemConfig type 9 subtype 931). The single fixed EnchantIDConfig row installs 7001 with
# attribute 101+7, the scroll stack drops from two to one in the committed 5009, and the bag
# item publishes the enchantment there; nothing worn changes, so no power follows.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-enchant-bag-$$" \
  --credential "e2e-password" \
  --create-role EnchantBagWatch --attack-monster 150010 --attack-skill 5003301 \
  --appraise-item 620 --enchant-equip 620 --enchant-scroll 621 \
  --stay-seconds 8 2>&1 | tee "$tmp/bot-enchant-bag.log"

grep -q "equipment appraised: entry=620 guid=[0-9][0-9]* result=0 score=40" "$tmp/bot-enchant-bag.log"
grep -q "equipment enchanted: entry=620 guid=[0-9][0-9]* enchant=7001 worn=false scroll=1" "$tmp/bot-enchant-bag.log"

# The same enchant on the worn copy: appraise, wear it on grid 3, then enchant. The 5007
# carries the enchantment and the enchant row's 25 power is published by 31502/31503.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-enchant-worn-$$" \
  --credential "e2e-password" \
  --create-role EnchantWornWatch --attack-monster 150010 --attack-skill 5003301 \
  --appraise-item 620 --equip-item 620 --enchant-equip 620 --enchant-scroll 621 \
  --stay-seconds 9 2>&1 | tee "$tmp/bot-enchant-worn.log"

grep -q "equipped: entry=620 pos=3 score=40" "$tmp/bot-enchant-worn.log"
grep -q "equipment enchanted: entry=620 guid=[0-9][0-9]* enchant=7001 worn=true power=25 season=0 scroll=1" "$tmp/bot-enchant-worn.log"

# A scroll guid that is not in the bag fails closed: result 150, enchantId and type 0, and
# the bag snapshot proves neither the real scroll nor any currency was consumed.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-enchant-refused-$$" \
  --credential "e2e-password" \
  --create-role EnchantNoWatch --attack-monster 150010 --attack-skill 5003301 \
  --appraise-item 620 --enchant-equip 620 --enchant-scroll 621 --enchant-missing-scroll \
  --stay-seconds 8 2>&1 | tee "$tmp/bot-enchant-refused.log"

grep -q "equipment enchant refused: entry=620 guid=[0-9][0-9]* result=150 scroll=2 currency=0" "$tmp/bot-enchant-refused.log"

# Saved equipment sets: appraise and wear the item into plan 0, rename it, switch to empty
# plan 1 and back. Each switch publishes 5009/5007 before its 31413 reply.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-equip-plan-$$" \
  --credential "e2e-password" \
  --create-role PlanWatch --attack-monster 150010 --attack-skill 5003301 \
  --appraise-item 620 --equip-item 620 --equip-plan-cycle \
  --stay-seconds 10 2>&1 | tee "$tmp/bot-equip-plan.log"

grep -q "equipment plan cycled: entry=620 guid=[0-9][0-9]* name=First" "$tmp/bot-equip-plan.log"

# Card sockets: wear the armor, insert card 700 into grid 3/socket 1, then remove it.
# Each phase publishes 5009 storagePack and power before the reply; removal restores pack 3.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-card-$$" \
  --credential "e2e-password" \
  --create-role CardWatch --attack-monster 150010 --attack-skill 5003301 \
  --appraise-item 620 --equip-item 620 --card-cycle 700 --card-plan-cycle \
  --stay-seconds 10 2>&1 | tee "$tmp/bot-card.log"

grep -Eq "card socket cycled: entry=700 guid=[0-9][0-9]* grid=3 power=9 atk=[0-9]+->[0-9]+->[0-9]+" "$tmp/bot-card.log"
grep -Eq "card plan cycled: name=Cards current=1 empty=true restored=true atk=[0-9]+->[0-9]+" "$tmp/bot-card.log"

# 31408 swaps two active armor cards atomically. ATK is 3, 8, 8, 3, then 0 over the
# five phases; each 31008 and 31502 must precede its mutation reply.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-card-transfer-$$" \
  --credential "e2e-password" \
  --create-role CardSwapWatch --attack-monster 150010 --attack-skill 5003301 \
  --appraise-item 620 --equip-item 620 --card-cycle 702 --card-transfer-cycle 703 \
  --stay-seconds 12 2>&1 | tee "$tmp/bot-card-transfer.log"

grep -Eq "card socket transferred: entry=702 guid=[0-9][0-9]* second=703 guid=[0-9][0-9]* atk=[0-9]+->[0-9]+->[0-9]+->[0-9]+->[0-9]+ power=9->18->18->9->0" "$tmp/bot-card-transfer.log"

# 31409 pays one material and one currency row, then returns unappraised gear. The 5009
# exchange precedes its reply, which precedes the 5007 pity counter and rank craft count.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-craft-$$" \
  --credential "e2e-password" \
  --create-role CraftWatch --attack-monster 150010 --attack-skill 5003301 \
  --craft-rank 1 --craft-subtype 4 --craft-material 620=1 --craft-material 7=5 \
  --stay-seconds 8 2>&1 | tee "$tmp/bot-craft.log"

grep -q "equipment crafted: rank=1 subtype=4 entry=622 guid=[0-9][0-9]* count=1" "$tmp/bot-craft.log"

# An unknown rank/subtype recipe is refused before any material or counter changes.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-craft-refused-$$" \
  --credential "e2e-password" \
  --create-role CraftNoWatch --craft-rank 9 --craft-subtype 4 \
  --stay-seconds 3 2>&1 | tee "$tmp/bot-craft-refused.log"

grep -q "equipment craft refused: rank=9 subtype=4 result=661" "$tmp/bot-craft-refused.log"

# 31176 is routed and decoded over the encrypted game channel; an unknown job fails
# before lineage/level checks and leaves the selected role untouched.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-job-refused-$$" --credential "e2e-password" \
  --create-role JobRefused --transform-job 999999 --transform-expect-result 2051 \
  2>&1 | tee "$tmp/bot-job-refused.log"
grep -q "job transform response verified" "$tmp/bot-job-refused.log"

# Card progression opcodes are routed over the encrypted channel and fail before
# mutation when the target GUID does not exist.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-card-refused-$$" --credential "e2e-password" \
  --create-role CardRefused --card-level-up 999999 --card-upgrade-expect-result 150 \
  2>&1 | tee "$tmp/bot-card-level-refused.log"
grep -q "card level-up response verified" "$tmp/bot-card-level-refused.log"
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-card-refused-$$" --credential "e2e-password" \
  --card-star-up 999999 --card-upgrade-expect-result 150 \
  2>&1 | tee "$tmp/bot-card-star-refused.log"
grep -q "card star-up response verified" "$tmp/bot-card-star-refused.log"

# Switch to the default five-second interval. A second wing role stays past it; kill
# the process (no final save), restart against the same DB, and reselect the destination.
kill -TERM "$server_pid"
wait "$server_pid" 2>/dev/null || true
server_pid=""
python3 - "$tmp/prontera.toml" <<'PY'
import pathlib
import sys

config = pathlib.Path(sys.argv[1])
text = config.read_text()
config.write_text(text.replace("position_save_seconds = 30", "position_save_seconds = 5"))
PY
RUST_LOG="${RUST_LOG:-info}" ./target/debug/prontera-server --config "$tmp/prontera.toml" &
server_pid=$!
for _ in $(seq 1 100); do
  if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then
    break
  fi
  if ! kill -0 "$server_pid" 2>/dev/null; then
    echo "server exited during interval restart" >&2
    exit 1
  fi
  sleep 0.1
done
curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null
python3 -I - "$tmp/data/prontera.db" "$tmp/server-open-time" <<'PY'
import sqlite3
import sys

conn = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
row = conn.execute(
    "SELECT value FROM server_state WHERE key='server_open_time_secs'"
).fetchone()
assert row is not None and row[0] == open(sys.argv[2]).read().strip(), row
print("server opening day survived interval restart")
PY
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-periodic-wing-$$" --credential "e2e-password" \
  --create-role PeriodicWing --attack-monster 150003 --use-item 604 --use-item-map 20222 \
  --wait-after-item-use 6 2>&1 | tee "$tmp/bot-periodic-wing.log"
grep -q "item map switched: entry=604 scene=20222" "$tmp/bot-periodic-wing.log"
e2e_log_matches "$tmp/bot-periodic-wing.log" "post-item-use wait complete seconds=6"
kill -KILL "$server_pid"
wait "$server_pid" 2>/dev/null || true
server_pid=""
RUST_LOG="${RUST_LOG:-info}" ./target/debug/prontera-server --config "$tmp/prontera.toml" &
server_pid=$!
for _ in $(seq 1 100); do
  if curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null; then
    break
  fi
  if ! kill -0 "$server_pid" 2>/dev/null; then
    echo "server exited during checkpoint restart" >&2
    exit 1
  fi
  sleep 0.1
done
curl -sf "http://127.0.0.1:$http_port/prontera/status" >/dev/null
python3 -I - "$tmp/data/prontera.db" "$tmp/server-open-time" <<'PY'
import sqlite3
import sys

conn = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
row = conn.execute(
    "SELECT value FROM server_state WHERE key='server_open_time_secs'"
).fetchone()
assert row is not None and row[0] == open(sys.argv[2]).read().strip(), row
print("server opening day survived crash restart")
PY
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" \
  --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" \
  --identity "e2e-periodic-wing-$$" --credential "e2e-password" \
  --expect-scene 20222 --stay-seconds 1 2>&1 | tee "$tmp/bot-periodic-wing-reselect.log"
e2e_log_matches "$tmp/bot-periodic-wing-reselect.log" "role selected.*scene=20222"
# Map text chat: a third role first obtains a Butterfly Wing, then leaves map 10111.
# The sender and same-scene peer must see ACK + push; the departed role must not.
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "e2e-chat-depart-$$" \
  --credential "e2e-password" --create-role ChatDepartWatch \
  --attack-monster 150003 --expect-item 604 --stay-seconds 3 \
  2>&1 | tee "$tmp/chat-depart-gear.log"
grep -q "bag item: entry=604 stack=1" "$tmp/chat-depart-gear.log"

RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "e2e-chat-depart-$$" \
  --credential "e2e-password" --chat-group "@TGS#_4_10111" --chat-depart-map 20222 \
  > "$tmp/chat-depart.log" 2>&1 &
chat_depart_pid=$!
for _ in $(seq 1 100); do
  if grep -q "chat departure:" "$tmp/chat-depart.log" 2>/dev/null; then break; fi
  if ! kill -0 "$chat_depart_pid" 2>/dev/null; then cat "$tmp/chat-depart.log" >&2; exit 1; fi
  sleep 0.1
done
grep -q "chat departure:" "$tmp/chat-depart.log"

RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "e2e-chat-peer-$$" \
  --credential "e2e-password" --create-role ChatPeerWatch --chat-group "4_10111" \
  --expect-chat "map-chat-hello-界😀" > "$tmp/chat-peer.log" 2>&1 &
chat_peer_pid=$!
for _ in $(seq 1 100); do
  if grep -q "chat repeated join: replay=0" "$tmp/chat-peer.log" 2>/dev/null; then break; fi
  if ! kill -0 "$chat_peer_pid" 2>/dev/null; then cat "$tmp/chat-peer.log" >&2; exit 1; fi
  sleep 0.1
done
grep -q "chat repeated join: replay=0" "$tmp/chat-peer.log"
RUST_LOG=info ./target/debug/prontera-bot \
  --http "http://127.0.0.1:$http_port" --micro "127.0.0.1:$micro_port" \
  --game "127.0.0.1:$game_port" --identity "e2e-chat-sender-$$" \
  --credential "e2e-password" --create-role ChatSenderWatch --chat-group "4_10111" \
  --chat-send --expect-chat "map-chat-hello-界😀" 2>&1 | tee "$tmp/chat-sender.log"
if ! wait "$chat_peer_pid"; then cat "$tmp/chat-peer.log" >&2; exit 1; fi
if ! wait "$chat_depart_pid"; then cat "$tmp/chat-depart.log" >&2; exit 1; fi
grep -q "chat signature:" "$tmp/chat-sender.log"
grep -q "chat joined: group=4_10111 replay=0" "$tmp/chat-peer.log"
grep -q "chat repeated join: replay=0" "$tmp/chat-peer.log"
grep -q "chat push:" "$tmp/chat-peer.log"
grep -q "chat refusal: over-length and over-rate accepted=false pushes=0" "$tmp/chat-sender.log"
grep -q "chat departure: old membership refused scene=20222 old_replay=0" "$tmp/chat-depart.log"
grep -q "chat other scene: old_push=0" "$tmp/chat-depart.log"

python3 -I - "$tmp/data/prontera.db" <<'PY'
import sqlite3, sys
conn = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
count = conn.execute("SELECT COUNT(*) FROM operation_receipt WHERE command_kind = 'cd13a/kill-reward'").fetchone()[0]
assert count > 0, count
print(f"kill receipts verified: {count}")
PY

echo "e2e passed on ports $http_port/$micro_port/$game_port"
