# 脚本化副本剩余清单

更新时间：2026-12-23。范围仅服务端；客户端逻辑与素材不在本清单内。

## 当前目录状态

`crates/ro3-world/src/scripted_scenes.json` 共 12 个重建场景：

- 已进入脚本目录：12 个；其中 1022001 仍会在实际 actor 准入阶段因 companion 失败关闭。
- 目录解析失败关闭：0 个。
- 已进入目录不等于无条件可玩；实际进入仍由 `validate_scripted_scene` 校验地图、NPC、交互、技能、聊天和 actor 数据。

| 场景 | 名称 | 状态 | 剩余阻塞 |
| --- | --- | --- | --- |
| 1000201 | Ant Queen's Nest: vortex and egg passage | 已接入 | 无；slide/interaction/continuation 已接线 |
| 1000301 | Ant Queen's Nest: Bobo and the Deniro | 已接入 | 无；ride alone、drive、座位/3C/AOI、150% speed 与 `continuesTo=1000401` 已接线 |
| 1000401 | Maya's nest | 已接入 | 无；step guides 25/33 与 10021 同步已接线 |
| 1000501 | Airship | 已接入 | 无；cannon、飞船巡航、远程 AOI 与 10003 进度已接线 |
| 1010601 | Royal Palace ball | 已接入 | 无 |
| 1011301 | Prontera North Gate: Baphomet | 已接入 | 无 |
| 1022001 | Payon Forest: Eddga, Boya and Wule | 目录已接入，实际准入关闭 | companion actor 校验、AI、归属、击杀信用与死亡不复活 |
| 1051001 | Desert Crossroad | 已接入 | 无 |
| 3120402 | Culvert: Louie's game | 已接入 | 无 |
| 3120702 | Pharaoh: Relic and Pharaoh | 已接入 | 无；shelter 已接线 |
| 3120703 | Pharaoh: Louie's shell game | 已接入 | 无 |
| 3120802 | Moonlight Flower: hide-and-seek | 已接入 | 无；seek 多轮计时、搜索点、全体玩家判定与聊天已接线 |

## 剩余实现切片

### P1（已完成）：seek — 3120802

上游入口：`ScriptedDungeonService.HideAndSeek.cs`。

已补齐：

- [x] `rounds`、`searchedRadius`、`opening`、`round`、`countdown`、`longer`、`won`、`found` 的严格解析与引用校验。
- [x] 多轮状态机：开场 → 倒数 → 搜索 → 找到/超时 → 下一轮或结算。
- [x] 以搜索点为中心的半径判定，而不是普通 point trigger。
- [x] 全体已加载存活成员的共同完成/失败语义。
- [x] 聊天广播、重复触发幂等、步骤清理与离场取消。
- [x] 单元与 LoopState 集成测试覆盖找到重置、重复地点、全体成员、取消和两地点胜利。

依赖：现有 tick、场景广播、point/region 几何、30403 结算。无新增战斗或载具依赖。

### P2（已完成）：guides — 1000401 / 1000301

上游入口：`ScriptedDungeonService.Scripted.cs` 与任务/引导下发路径。

已补齐：

- [x] `m_kGuidePoints` 路线 ID 与点列解析；至少两点、坐标缺失/非有限值失败关闭。
- [x] `guides.routes` 严格解析、正整数校验、去重与场景路线引用校验。
- [x] 30401 快照和步骤开始/推进的 30404 同步 dungeon var 10021；空列表隐藏路线。
- [x] 通关发送空列表并清理引导状态；无逐步骤路线的单人场景默认显示全部路线。
- [x] 1000401 进入脚本目录并通过实际准入测试；1000301 的 guides 前置条件已就绪。

依赖：场景编辑器路线数据与现有 30401/30404 下发路径；不需要新战斗系统。

### P3（已完成）：cannon — 1000501

上游入口：`RaidTrialsService.Cannon.cs`。

已补齐：

- [x] `interaction` 登炮与 `fire` 技能授权；32702 UpperCannon 同步自身与观看者。
- [x] 32703 仅接受配置的 QuitStatus 动作；步骤推进、死亡、离场、断线和实例清理释放炮座。
- [x] 远程目标选择与冷却校验、普通战斗伤害及击杀信用。
- [x] `kPatrolList` 飞船从路线首点生成，按模板速度巡航并停留在终点。
- [x] 飞船远程 AOI 可见性，dungeon var 10003 同步 `[已击杀, 总数]`。
- [x] 1000501 进入脚本目录并通过实际准入与运行时测试。

依赖：场景编辑器路线数据、现有 actor/AOI 与普通战斗结算；territory 攻城炮台不直接套用。

### P4：companions — 1022001

上游入口：`RaidTrialsService.Companions.cs`。

需要补齐：

- companion actor 的独立 AI：索敌、技能选择、追击与回位。
- 队伍/参与者归属、友敌过滤、伤害与击杀信用。
- 死亡后不复活、步骤结束清理、Boss 目标切换。
- 与 AOI、技能命中、任务/副本结算的隔离。

依赖：需要新的 companion runtime 与战斗归属模型，范围最大之一。

### P5（已完成）：ride/drive + continuesTo — 1000301

上游入口：`ScriptedDungeonService.Ride.cs`。

已补齐：

- [x] 复用已解析的 `m_kGuidePoints` 路线，按地面 XZ 长度插值，晚 tick 跨越路线拐点。
- [x] `ride` + `alone` 的自动骑行、150% speed、起点延迟、清 buff、终点停靠与新 UID 重显。
- [x] `drive` 的玩家驾驶、32702 Vehicle 状态、32704 3C、31036 carry、32708 换座与 31074 驾驶朝向。
- [x] 驾驶期间绕过普通 nav/speed 校验，按上一位置到新位置的最多 100 个样本检测区域。
- [x] `DriveAfter` 到达前拒绝下车，到达后下车并等待 2500 ms 再推进步骤/传送。
- [x] `continuesTo` 默认 3000 ms 续关；显式 `continueAfterMs` 优先，保留 1000201 旧映射。
- [x] 步骤推进、死亡、离场、断线和实例清理释放座位、carry 与 ride runtime。
- [x] 1000301 进入脚本目录并通过实际准入、alone 重显、驾驶区域采样、下车延迟与续关测试。

依赖：guides 路线模型、场景 actor/AOI 与既有场景续接。无数据库 Schema 或 protobuf 字段变更；真实客户端显示与手感仍需单独验证。

## 独立大项

以下不属于 12 个重建脚本场景，但仍在副本 backlog：

- raid trial：`RaidTrialsService.*` 约 3000 行，包含 shelter、cannon、companions、spin、sweep、bonds、links、charge、waves 等完整战斗玩法。
- tower：`TowerService.*` 与 `TowerPetUnit`，包含楼层、宠物、属性压制和持久化进度。

## 建议顺序

1. companions：新建 AI 与归属体系，解锁 1022001。
2. raid trial / tower：作为独立系统重新切片，不混入上述场景修补。
