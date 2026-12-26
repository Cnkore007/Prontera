# Prontera 与 ro3emu 完整度对比

更新时间：2026-12-26。

## 对比基线

| 项目 | 提交 |
| --- | --- |
| Prontera | [`8031083`](https://github.com/Cnkore007/Prontera/commit/8031083) + 本地 Melody P2–P3 / ChaosCourt / 剧情与拍卖切片（基于 `v0.0.3`） |
| ro3emu C# 服务端 | [`0e45b36570be414754f04f7493675e5425a0a12b`](https://github.com/aethai/ro3emu-server/commit/0e45b36570be414754f04f7493675e5425a0a12b)（`v1.0.42`） |
| 上次 C# 审计基线 | `b2b6fba77e618e612ed79c5e0fe09031959c68f6` |
| Rust 参考仓库 | [`8a387c9da158e7b1b4d9035f9c6394bebf10a4be`](https://github.com/Cnkore007/ro3emu-rs/commit/8a387c9da158e7b1b4d9035f9c6394bebf10a4be) |

本报告对比的是 **当前 ro3emu 已实现的服务端功能**，不是原始官服。ro3emu 自己也明确列出未完成的 Boss 脚本机制和部分简化剧情阶段，因此“100% ro3emu”仍不等于“100% 原服”。

## 结论

- Prontera 的核心服务端骨架已接近 ro3emu：登录、双 Gate、单线程世界循环、SQLite WAL、场景/AOI、战斗、背包装备、社交、公会、领土与生活职业均有可运行路径。
- 内容广度仍有明显差距。上次按上游 113 个领域 `*Service.cs` 根等权统计的历史快照为：**20 个主路径覆盖、53 个部分覆盖、40 个缺失**；本轮新增实现后尚未重算。
- 历史快照以“主路径覆盖 = 1、部分覆盖 = 0.5、缺失 = 0”计算，粗粒度覆盖率为 **41.2%**，至少存在可玩路径的服务占 **64.6%**。这些不是当前完成率，也不代表代码质量、代码行覆盖率或真实客户端兼容率。
- 当前主要缺口集中在：通用宠物跟随/战斗、图腾技能效果、Emblem 完整养成、坐骑属性、Starshatter、Survivor 商店/遭遇/观战/周任务、完整攻城与阵营世界。Mock Battle 与 Survivor 核心服务端子集、经济、语音、酒馆、冒险团和基础外观/成长已补齐；Ilmata 拍卖闭环已补齐，玩家上架是上游明确不注册的客户端契约。
- ro3emu `v1.0.42` 相对上次审计基线主要新增登录、生命周期、tick recorder、dormancy 与 combat stats 性能优化；Prontera 已补齐 Ride 路线与驾驶切片、companions、16 脚本/50 raid trial 全目录、Tower/Valhalla/Realm/Training、技能 cleanse、Melody 30% 与 ChaosCourt 服务端闭环。

## 统计口径

- **主路径覆盖**：权威运行时、持久化、协议路径和自动化测试均存在；允许少量边界或表现缺口。
- **部分覆盖**：已有可运行子集，但上游主要分支、玩法或持久化流程仍缺失。
- **缺失**：没有可玩的权威服务端路径；仅有协议定义、配置读取或占位投影不计入覆盖。
- Service 根按 `src/Ro3Emu.Server/Game/*/*Service.cs` 统计，不把 partial 文件、配置表类型、客户端补丁或测试文件重复计入。

## 规模指标

| 指标 | ro3emu C# | Prontera | 说明 |
| --- | ---: | ---: | --- |
| 领域 Service 根 | 113 | 不直接对应 | 用于本报告的功能清单 |
| 游戏层 C# / Rust 行数 | 145,679 | 159,261 | 语言和测试密度不同，不能据此判断完成度 |
| 入站 `routes.Map` 注册 | 508 | 339 个协议常量、357 个分发匹配臂 | 两套路由组织方式不同，数量不是一一对应 |
| 协议 `.proto` | 147 | 147 | Prontera 的协议覆盖面较完整 |
| 配置表类型 | 307 | 动态 JSON/TSV 读取 | 配置组织方式不同 |
| 自动化测试证据 | 1,731 个 `[Fact]` / `[Theory]` | 1,229 个通过用例（串行、16 MiB 测试线程栈） | 上游还有 LoadTest、Bot、Setup、Patcher 测试项目；默认并行会触发既有重连测试栈上限 |
| SQLite Schema | v9 | v70 | 迁移策略和表拆分不同，版本号不可直接比较 |

## 分系统对比

| 系统 | ro3emu 当前实现 | Prontera 当前实现 | 判断 |
| --- | --- | --- | --- |
| 协议、HTTP、MicroGate、GameGate | 完整客户端协议、双 Gate、HTTP、面板与语音入口 | 147 份 proto、RSA/zlib/RC4、HTTP/MicroGate/GameGate、静音重连、77017–77019 语音消息 | 核心协议覆盖高；面板与启动器缺失 |
| 账号、会话、封禁、重连 | 账号、令牌、封禁、角色会话、断线恢复、关服 drain | PBKDF2、令牌、封禁、同角色重连、grace、最终保存与 drain | 主路径覆盖 |
| 地图、场景、导航、AOI | 场景、传送、Kafra、wing、频道、区域、可见性、夜景 | 场景、导航高度、传送、Kafra、wing、频道、AOI、区域触发 | 主路径覆盖；夜景和部分最新可见性语义缺失 |
| 角色成长、技能、天赋 | 等级/职业经验、属性、技能、天赋、共鸣、Paragon、职业专精 | 属性、等级/职业经验、技能、天赋、Emblem/Job Resonance、Paragon、职业专精、战力 | 部分覆盖；职业专精任务目标、坐骑属性与边界待补 |
| 战斗、Buff、怪物 AI | 伤害/治疗、控制、能量、光环、Boss 技能、召唤、宠物战斗、cleanse | 普攻/技能、Buff/Debuff、护盾、周期效果、光环、控制、技能 cleanse、Boss 轮转/召唤/地面物/位移 | 部分覆盖；宠物战斗与完整技能族仍缺失 |
| 背包、装备、卡牌、制造 | 装备、鉴定、词条、强化、精炼、卡牌图鉴/闪卡、制造、附魔、时装/坐骑/图腾 | 背包、装备、鉴定、强化、精炼、卡牌镶嵌/升级/方案、制造、附魔、奖励盒、时装/坐骑/职业专精/图腾 | 部分覆盖；图鉴/闪卡、图腾技能效果与坐骑属性缺失 |
| 生活职业与 Bonus Time | 职业、配方、采集、称号、活力、魔法食物、AFK | 职业、锻造、采集/小游戏、称号/技能修正、活力药剂、魔法食物、季节重置、Bonus Time | 主路径覆盖；Type 35 同样明确排除 |
| 任务、日常、活动 | 47 个 NewActivity 行、任务域、活动通行证、月卡、抽卡、探索、Journey、Season Eve 等 | 任务子集、每日/每周、七日签到、阶段/成长、MVP、Rift、Mock Battle 战场、Survivor 核心流程 | 部分覆盖；大量活动与 Survivor 商店/遭遇/观战/周任务仍缺失 |
| 普通副本与匹配 | 单人/组队实例、匹配、统计、义务结算、Phantom/Valhalla/Realm/Tower/Training | 单人/组队实例、匹配、波次、统计；Tower、Valhalla、Realm、Training 服务端闭环已接入 | 部分覆盖；Phantom 与官方客户端特殊副本完整表现未验证 |
| 脚本化剧情副本 | 12 个重建场景及 Ride、Cannon、Companion、Raid Trials 等 | 12 个目录场景全部进入目录；guides、cannon、seek/shelter/slide/shuffle、ride/drive、companions 与续关已接入；16 个 raid 脚本、50 个 trial、12 种规则已接入 | 部分覆盖；全目录不表示真实客户端或 inferred 规则已认证 |
| OnePiece / Rift | 公共地图、队伍 ready check、私有 Boss、奖励与 tracker | 公共石柱、轮次、ready check、私有房间、超时/团灭、持久化奖励 | 主路径覆盖；三客户端加密 E2E 待补 |
| Mock Battle / Survivor | Mock 40v40、Survivor 职业/观战/商店/遭遇/周任务 | Mock 40v40 战场/计分/Madogear/原子奖励，Survivor 匹配/职业/选点/毒圈/物资/复活/排名/积分 | 两者均为部分覆盖；Survivor 商店、Magic Dice/Adventure、完整 follow、观战与周任务缺失；真实客户端未验证 |
| Ilmata / Guild Challenge | 管理、单/多场景、Whale、Melody 90%/30%/P2–P3、ChaosCourt、剧情与拍卖 | 管理、单/多场景、Whale 迁移/鲸背、Melody P2–P3/Opening Movement、ChaosCourt、剧情/Kafra/大厅、个人奖励与拍卖闭环 | 部分覆盖；代理/预购/批量/世界转移/dungeon 放弃与流拍/绑定邮件/个人历史已实现；玩家上架为上游禁止契约，inferred 规则与真实客户端兼容未验证 |
| 公会 | 创建、科技、建筑、之家、篝火、商队、黑市、联赛、招募、弹劾、合并、狩猎、语音 | 创建、科技、建筑、之家、篝火、商队、黑市、联赛、邮件、召集 | 部分覆盖；弹劾、合并、狩猎、语音、雕像和精英赛制缺失 |
| 领土、攻城、阵营 | 领土战、拍卖、战争机器、护送、荣耀、完整攻城与阵营日常 | 领土层级、拍卖、队列、据点、机器/载具/炮弹、护送、赛季荣耀 | 部分覆盖；攻城器械/城墙/弓箭/召唤台及阵营世界缺失 |
| 交易与经济 | 玩家交易、摊位、世界/公会/活动拍卖、礼物码、付费商品 | NPC/点/公会商店、货币兑换、公会黑市、领土/世界/活动拍卖、邮件、玩家市场/托管交易、摊位、礼物码 | 部分覆盖；真实支付未接入，拍卖与玩家交易专项客户端验证待补 |
| 社交 | 好友群组/礼物、队伍、聊天/号角、语音、酒馆、冒险团、评价、社交外观 | 地图/队伍/私聊、离线消息、好友、五人队伍、邮件、语音、酒馆、冒险团 | 部分覆盖；好友群组/礼物、评价与社交外观缺失 |
| 宠物、坐骑、图腾、时装 | 宠物孵化/战斗/跟随、坐骑、神圣图腾、时装 | Tower 宠物编队/战斗、通用宠物孵化/升级/编队/支援、坐骑租赁/骑乘、时装、图腾/Emblem/Paragon 服务端闭环 | 部分覆盖；通用宠物跟随/战斗、图腾技能实际效果与坐骑属性缺失 |
| Web 面板与客户端工具 | 玩家/管理面板、GM、Wiki、启动器、补丁、更新器、数据导出、负载测试 | `/status`、`/metrics`、`/online`、系统邮件与无头 bot/E2E | 明显缺失 |

## ro3emu 最新增量

上次审计基线 `b2b6fba` 到当前 `3e36416` 共涉及 70 个文件、约 1,926 行新增和 338 行删除。与 Prontera 相关的主要增量如下：

| 上游增量 | 上游入口 | Prontera 状态 |
| --- | --- | --- |
| Melody 30% Opening Movement：52 秒音符阶段、红蓝变身、三轮音符、击退与爆炸 | `MelodyStaffService.cs` | 已接入服务端闭环、重连补发与 Boss 隐藏/重建；真实客户端表现未验证 |
| 15% 末段 Harp、Shadow/Almagia、Bagpipe 声刃、三角/方形/环形弹道、水墙与漩涡 | `MelodyBulletsService.cs`、`ScriptedDungeonService.Melody*.cs` | 已接入服务端闭环、离场续飞、扫掠命中、Lope 回避与清理；inferred 规则及真实客户端表现未验证 |
| Ride 路线长度/采样/拐点提取与房间循环生命周期修复 | `RideRoute.cs`、`ScriptedDungeonService.Ride.cs` | 已接入路线、alone、drive、座位与续关；真实客户端手感未验证 |
| ChaosCourt 改为房间循环调度，修复离场玩家 buff 清理和并发运行状态 | `ChaosCourtService*.cs` | 已接入三阶段、血量地板/跳阶段、预警数据、随机选择、Kun/灯光/音乐盒/音符与清理；inferred 规则及真实客户端表现未验证 |
| 技能 cleanse：Silence/Blind/Stun/Frozen/Petrify 与毒类 debuff 清理 | `SkillCleanse.cs` | 已接入锁定、范围与治疗命中；含 +50/+79 副本、不可驱散限制及 Detoxify 持续毒免疫 |
| Ilmata 开场/通关剧情、Kafra 大厅与活动拍卖 | `GuildChallengeService.Ending.cs`、`AuctionService.cs`、`AuctionService.Guild.cs`、`GuildLeagueService.Settlement.cs` | 已接入剧情门禁/超时、大厅与客户端续关、活动 125 发布、手动/固定价/代理竞价、到期结算、分红、普通副本资格/ready/finalize 与联赛胜负档/未达标邮件生产链；Event/GM 边界、通用邮件精确物品快照和完整联赛战斗赛制仍待补，玩家上架为上游未注册契约 |
| Whale 迁移、逃脱与鲸背脚本修复 | `ScriptedDungeonService.Whale*.cs`、`WhaleBackService.cs` | 已有 Whale 子集，需要逐条回归对齐 |
| 场景可见性、社交 owner cache、UserData/Mail 所有权修复 | `World.Visibility.cs`、`SocialOwnerCache.cs`、`UserDataService.cs` | 部分具备同类机制，未按最新语义对齐 |
| Adventure、Festival、Prontera Defense、NewActivity 调整 | 对应 ActivityService | 多数系统缺失 |
| Loop lane profiling 与服务器指标扩展 | `LoopProfileLog.cs`、`ServerMetrics.cs` | 有基础指标，缺少对应循环剖析 |

`3e36416` 到 `0e45b365`（`v1.0.42`）共 60 个文件、约 1,657 行新增和 257 行删除，主要是登录/生命周期 contention、tick recorder、怪物 dormancy、属性 memo、启动初始化与指标扩展；没有新增第二个脚本副本玩法切片。

## 本轮追平增量

- 按上游 `SceneEditorGuides` 解析 `m_kGuidePoints`，保留路线 ID、点序和有效路径。
- 按 `ScriptedDungeonService.GuideWays.cs` 实现 dungeon var 10021：30401 快照、步骤 30404、通关空列表清理，以及无逐步骤路线场景的全路线默认值。
- `1000401 Maya's nest` 进入脚本目录并通过实际准入测试；`1000301` 的 guides 前置条件已就绪。
- 按 `SceneEditorGuides.Patrols` 解析 `kPatrolList`，飞船从路线首点生成并按模板速度巡航。
- 按 `RaidTrialsService.Cannon.cs` 接入 CommonCannon 的 32702/32703/31102、远程目标与冷却校验、普通战斗伤害、远程 AOI 与 dungeon var 10003。
- `1000501 Airship` 进入脚本目录并通过实际准入、登炮/离炮、开火、巡航与击杀进度测试。
- 按 `RideRoute.cs` 实现地面 XZ 长度、插值、leg 与晚 tick 拐点；alone ride 清 buff 并以新 UID 重显。
- 按 `ScriptedDungeonService.Ride.cs` 接入 Vehicle 32702、3C 32704、carry 31036、换座 32708、朝向 31074、驾驶区域线段采样、下车延迟与 `continuesTo` 默认 3000 ms 续关；`1000301` 通过实际准入和运行时测试。
- 按 `RaidTrialsService.Companions.cs`、`CompanionUnit.cs` 与 `MonsterService.Companions.cs` 接入独立友方 UID/AOI、严格 actor 准入、索敌/技能/追击/回位、玩家优先目标、伤害与击杀信用、普通攻击及 Boss 范围反击、死亡不复活和步骤/实例清理；`1022001` 通过合成客户端数据下的实际准入与运行时测试。
- 按 `RaidTrialsService.RaidTrials.cs`、`RaidTrialVerdict.cs` 与 `raid-trials.json` 的 `nasha` 接入第一块 raid trial：多人副本 Boss 触发、25 秒计时、每玩家 type-4 圈点、倒计时提示、15 秒 Boss hold/show、圈内 Perfect State、圈外 35% 最大生命伤害、AOI 重同步与中断/实例清理；未支持规则失败关闭。
- 按上游静态规则扩展到 Maya、Osiris、Pharaoh、Orc Hero 与 Baphomet：玩家脚下圈点在启动时冻结，`shelter` 使用 Boss→掩体阴影，`spread` 标记玩家及附近玩家并去重；每个 trial 独立重复调度，结束后保留 6 秒安静间隔。
- 按 `SkillCleanse.cs` 与 `CombatEffectsService.ApplyFriendlyRecipientsAsync` 接入技能净化：锁定、范围和治疗命中均先处理 Buff/治疗，再按 `_kLogicData` 类别及 +50/+79 副本驱散；保留友方、无关类别与 `_iDisperse=0` 的控制。Antidote/Detoxify 额外清除不可驱散的毒类副本，Detoxify 的 15011 组 Buff 存续期间拒绝外部毒 Buff。
- 按 `MelodyStaffService.cs` 接入 30% Opening Movement：52 秒阶段、三轮 15 秒音符、红蓝形态、4 米同色触碰、异色击退、30% 最大生命爆炸、场景/镜头/BGM 恢复、重连补发，以及先 31037 移除、1.5 秒后重建 Boss 的两步协议序列。
- 按 `ChaosCourtService*.cs` 接入三阶段脚本：70%/40% 血量地板与跨阈值跳阶段、Almagia/8 雕像、EffectData `m_kWarningRange` 时长/圆形/环带/矩形几何、每场独立种子随机目标、红蓝音符、Kun 吸/推/俯冲/漩涡、灯光、音乐盒水柱、冲击波和脚本单位伤害/奖励隔离；大量判定仍继承上游 inferred 边界。
- 按 `MelodyBulletsService.cs` 与 `ScriptedDungeonService.Melody*.cs` 补齐 Melody P2–P3：90% 重试不延长 Almagia 生命周期、15% 真实末段行 6008100、70% Shadow/水墙、48.3% 五脉冲漩涡，以及环形/旋转/三角/方形/Easy 方形声刃。类型 10 弹体支持移动与 AOI、扫掠碰撞、每轮每玩家一次命中；Almagia 离场后弹体继续飞行，Lope 腾空回避仍按施法者识别，实例/死亡/重启统一清理。
- 按 `GuildChallengeService.Ending.cs` 接入 3005/3006/3007 剧情、结果门禁与 60 秒 inferred 超时、Kafra 4115001、Whale 大厅及客户端 30400 逐人续关。Schema v61 接入活动 125 拍卖来源、手动/固定价/代理竞价、预购暂停恢复、批量操作、世界转移、dungeon 放弃/流拍分配、分红、个人历史与绑定邮件 Outbox；发布以冻结 attempt 身份去重，旧日志缺少奖励变体身份时跳过恢复。
- 按 `AuctionService.RecordDungeonClear`/`FinalizeDungeonRunCoreAsync` 与 `GuildLeagueService.Settlement` 补齐普通副本和联赛拍卖生产者：个人奖励与资格同事务、ready/finalize 恢复、人数档与胜负档、持久参赛者/比赛日程、当前成员复核、模板 1124 邮件与 schema v62 自愈。联赛当前使用简化的 20 分/击杀与 10:1 公会积分折算，未移植占点、夺旗、助攻、队长、Boss 波次和士气；普通副本断线结算后的 ready 重放与旧联赛结果表的多组身份仍是明确边界。
- 按 `RaidTrialsService.*` 与 `raid-trials.json` 补齐其余 raid：占位、击杀、采集、携带、守卫、诱导、冲锋、组合，以及牵引、连线、移动扫掠、旋转激光、引信、波次、NPC 交互与清理；共 16 脚本/50 trial/12 规则。引信在启动时初始化并按各自绝对截止时间判定，冲锋冻结目标并用导航截止位置结算，携带命中消费 buff，范围破坏只清理落地命中对象。
- 按 `TowerService.*`、`TowerPetUnit`、`PetCombatService.TowerPets` 接入楼层、动态难度、属性压制、宠物编队/AI/支援/护盾/顺位补位与首通奖励；Schema v63 保存 `role.pets` 权威名册。
- 按 `ValhallaService`、`RealmOfGodsService.*`、`TrainingService` 接入挑战/祈祷、准备/共享复活/荣誉/首通、倒数/DPS/奖励及恢复。Realm 以实例创建时的队长身份执行开始/30125/首通路径，恢复保留首通记录。
- Training 完成时原子保存 Schema v64 的权威结果 BLOB、同步 5069/30401 并推进任务 210006，重复完成不重复计数；重置重建假人并下发空闲快照。
- Tower 结算接入 101007/101010 参与/胜利计数和 101014/104008 最高楼层，Valhalla 通关接入 334001；任务进度与副本奖励同事务提交，并在登录和接取任务时补算历史状态。

## Service 根覆盖统计（2026-12-22 历史快照）

以下分类保留审计时点证据；本轮 Mock Battle、Survivor、经济和角色社交增量不在这里重新计分，不能把表中的“缺失”直接当作当前状态。当前状态以“分系统对比”和优先建议为准。

| 领域 | 主路径覆盖 | 部分覆盖 | 缺失 | 合计 |
| --- | ---: | ---: | ---: | ---: |
| Activities | 2 | 12 | 15 | 29 |
| Character | 4 | 12 | 9 | 25 |
| Combat | 0 | 5 | 1 | 6 |
| Core | 6 | 1 | 0 | 7 |
| Dungeon | 4 | 10 | 0 | 14 |
| Guild | 3 | 5 | 3 | 11 |
| Market | 1 | 1 | 3 | 5 |
| Social | 1 | 4 | 6 | 11 |
| Territory | 1 | 2 | 2 | 5 |
| **合计** | **20** | **53** | **40** | **113** |

### 领域明细

- **Activities**：主路径 `RiftBattleService`、`WildAfkService`；部分 `CasualBattleService`、`DailyActivityService`、`GrowthClassService`、`GuideService`、`MvpService`、`RankRewardService`、`SeasonService`、`SeasonTalentService`、`TaskDomainService`、`TaskService`、`TimedBattleService`、`TimedEventService`；缺失 `AchievementService`、`ActivityPassService`、`AdventureActivityService`、`ChickenBattleService`、`ChickenEncounterService`、`FestivalService`、`FirstHeartService`、`FlyingDragonService`、`LotteryService`、`MonsterHuntService`、`NewActivityService`、`NightCycleService`、`PronteraDefenseService`、`SeasonPageService`、`SeasonRefineService`。
- **Character**：主路径 `AppraisalService`、`EnchantService`、`GatheringService`、`LifeJobService`；部分 `AwardService`、`CardService`、`CharacterInventoryService`、`CharacterService`、`CharacterStatsService`、`EquipmentService`、`FunctionService`、`ItemBoxService`、`PowerService`、`RewardService`、`SkillService`、`TitleService`；缺失 `CareerSpecialService`、`EmblemService`、`GenreService`、`MountService`、`ParagonService`、`PetFollowerService`、`PetService`、`TotemService`、`WardrobeService`。
- **Combat**：主路径 无；部分 `BuffService`、`CombatEffectsService`、`CombatService`、`MonsterService`、`PetCombatService`、`SkillCastingService`；缺失 无。
- **Core**：主路径 `ReconnectService`、`RoleSessionService`、`SceneService`、`WorldCommonService`、`WorldCoreService`、`WorldInteractionService`；部分 `WorldEffectsService`；缺失 无。
- **Dungeon**：主路径 `InstanceService`、`RealmOfGodsService`、`TowerService`、`TrainingService`、`ValhallaService`；部分 `ChaosCourtService`、`DungeonMatchService`、`DungeonService`、`DungeonStatisticsService`、`MelodyBulletsService`、`MelodyStaffService`、`RaidTrialsService`、`ScriptedDungeonService`、`WhaleBackService`；缺失 无。
- **Guild**：主路径 `GuildCampfireService`、`GuildCaravanService`、`GuildTechService`；部分 `GuildChallengeService`、`GuildHomeService`、`GuildLeagueService`、`GuildService`、`GuildWartimeService`；缺失 `DraculaWeddingService`、`GuildHuntingService`、`GuildVoiceService`。
- **Market**：主路径 `AuctionService`；部分 `ShopService`；缺失 `GiftCodeService`、`StallsService`、`TradeService`。
- **Social**：主路径 `MailService`；部分 `ChatService`、`FriendExtraService`、`PersonalService`、`TeamService`；`AdventureGroupService` 与 `TavernService` 已补齐服务端子集，仍缺 `EmojiService`、`FeedbackService`、`PraiseService`、`SocialOutfitService`。
- **Territory**：主路径 `TerritoryEscortService`；部分 `TerritoryWarsService`、`WarMachineService`；缺失 `FactionWorldService`、`SiegeService`。

## 优先建议

1. **继续对齐 Ilmata 增量**：战斗 P2–P3、剧情/Kafra/大厅和拍卖闭环已完成；下一步是真实客户端验证。玩家上架保持关闭，与上游客户端契约一致。
2. **验证脚本副本基础能力**：companions、ride/drive、raid trial 全目录与 Tower/Valhalla/Realm/Training 已完成；下一步是官方客户端回放与 inferred 规则录制对照。
3. **验证并补 Mock Battle 与 Survivor 剩余分支**：当前已具备 Mock 战场和 Survivor 核心闭环；下一步是官方客户端回放，以及 Survivor 商店、Magic Dice/Adventure、完整 follow、观战与周任务。
4. **补角色成长剩余闭环**：通用宠物跟随/战斗、图腾技能效果、Emblem 完整养成、坐骑属性与职业专精任务目标。
5. **补公会与领土**：弹劾、合并、狩猎、精英赛制、助攻、完整攻城与阵营世界。
6. **最后补产品化能力**：Web 面板、客户端补丁/启动器、负载测试和真实客户端验证。

## 验证边界

- 本报告是源码级对比，没有在当前机器上运行 ro3emu 的完整 .NET 测试套件，也没有进行官方客户端实测。
- 2026-12-22 审计时点已验证：Debug 1,229 个测试通过、严格 Clippy 零警告、`cargo audit` 通过（5 条既有警告）、加密 E2E 通过并记录 25 条 kill receipts，队伍、公会与副本专项 E2E 通过；Melody 专项 19 个测试通过。本轮最新验证结果见 `PROJECT_STATUS.md`。
- 上游大量规则标有 **(inferred)**；其文档也明确说明许多行为未经过原生客户端验证。因此本报告比较的是两套服务端实现，不是原服行为认证。
