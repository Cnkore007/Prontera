# 项目进度核对

更新时间：2026-12-25。发布版本为 `v0.0.3`，核对对象为 `main`；v0.0.2 反馈中的公会扣费、队伍标记与 MVP 简报回归已修复。

当前功能分支基于 `v0.0.3`，继续补齐脚本化 ride/drive、companions、续关、raid trial 静态切片与 Ilmata/ChaosCourt 脚本。

本文件是当前进度快照；各切片的实现细节和审计历史保留在 `PARITY_UPDATE_*.md`、`CONTENT_GAP.md` 与 `SCRIPTED_GAPS.md` 中。

与当前 ro3emu C# 服务端的逐系统对比见 [RO3EMU_PARITY_2026-12-22.md](RO3EMU_PARITY_2026-12-22.md)。

## 结论

- v0.0.3 发布整理与 Issue #9 修复已合并到 `main`；本轮没有重置或覆盖既有功能改动。
- 当前数据库 Schema 为 **v58**，工作区包含 12 个 crate，输出 `prontera-server` 与 `prontera-bot`。
- 基础服务端链路、生活职业、Rift 权威运行时、Mock Battle 可用性壳、Guild Challenge/Whale/Melody 子集和 Boss 轮转均有自动化测试覆盖。
- 脚本化 guides 路线已接入，`1000401 Maya's nest` 进入目录并通过实际准入测试。
- 脚本化 cannon 已接入，`1000501 Airship` 进入目录；登炮、离炮、开火、飞船巡航、远程 AOI 与 10003 击杀进度均有自动化覆盖。
- 脚本化 ride/drive 已接入，`1000301 Bobo and the Deniro` 进入目录；alone 路线、座位/3C/carry、驾驶区域采样、下车延迟与 `continuesTo=1000401` 均有自动化覆盖。
- 脚本化 companions 已接入，`1022001 Payon Forest` 的友方 NPC 具备独立 AI、玩家优先索敌、击杀信用、Boss 范围命中与死亡不复活；真实客户端表现仍未验证。
- Melody 30% Opening Movement 已接入：52 秒阶段、三轮红蓝音符、同色触碰移除、异色击退、剩余音符 30% 最大生命爆炸，以及场景/镜头/BGM 恢复、重连补发和 Boss 隐藏后重建。
- ChaosCourt 已接入三阶段权威脚本：70%/40% 血量地板、跨阈值跳阶段、Almagia/雕像、EffectData 预警时长与几何、按场种子随机选择、红蓝音符、Kun、灯光、音乐盒水柱、冲击波和脚本单位清理；上游 inferred 规则与真实客户端表现仍未验证。
- raid trial 静态切片已接入：6 个脚本、8 个 trial 覆盖 `stand`、`avoid`、`spread`、`shelter`，包含玩家脚下冻结圈点、Boss 阴影、标记玩家去重、重复调度、buff 与清理；其余 10 个脚本、42 个 trial 未启用。
- 首章 `101000 → 102016` 的 24 个任务已形成服务端闭环并测试到首次转职；真实导出首章审计零错误，但仍有 3 个客户端追踪点和 2 个任务材料来源缺口，未宣称真实客户端完整跑通。
- 已修复 v0.0.2 反馈中的公会创建不扣展示材料、队伍标记未接线和野外 MVP 简报缺失/无复活倒计时；相关协议与重连路径已补自动化覆盖。
- “已实现”仅表示当前服务端与加密协议路径形成闭环，不等于完整上游 parity 或真实客户端显示兼容。

## v0.0.3 修复与 v0.0.2 反馈状态

- 已修：公会创建按 `GuildCreateCostShow` 扣费；42015 队伍标记支持 10 槽并同步/重连恢复；43009 野外 MVP 简报返回全部配置 MVP 和复活倒计时。
- 已接入：CI、Dependabot、`cargo audit`、Secret Scanning、Push Protection 与 PR 检查清单。
- 待独立功能切片：魔物征讨计数、图鉴、精灵之塔、完整衣橱持久化与交互。
- 待真实客户端复现：进入世界时的连接失败/重连提示、新手主线客户端追踪点。
- 协议边界：当前普通队伍为 5 人；客户端协议没有 6 人队伍类型，不能把 Issue 中的“6 人队伍”直接映射为现有 `TeamTypeFive`。
- 验证：`cargo test --workspace --locked` 1103 passed；Clippy、格式、Shell 语法、`cargo audit`、主 E2E、队伍 E2E 与公会 E2E 均通过。审计保留 5 条既有警告（1 条 unmaintained、4 条 yanked）。

## 系统进度

| 系统 | 当前状态 | 主要边界 |
| --- | --- | --- |
| 账号、场景、导航、战斗、经济、社交、公会、领土 | 已实现当前支持子集 | 完整任务、攻城、阵营与复杂运营内容仍未完成 |
| 新手首章 | 24 个任务服务端链已跑通到一转 | 真实导出缺 3 个追踪点与 2 个任务材料来源 |
| 生活职业、锻造、采集、称号、活力药剂、魔法食物 | 已实现 | Type 35 因缺少 recipe 20054 保持排除，与上游一致 |
| OnePiece / Rift | 权威公共地图与私有房间已实现 | 三客户端加密 Boss/奖励 E2E 仍待补 |
| Mock Battle / Leisure Forty | 非可玩可用性壳 | 战场生成、PvP/PvE 计分、虚拟队伍、Madogear 与奖励未实现 |
| Ilmata / Guild Challenge | 管理、单场景战斗、Whale 迁移、Melody 90% Harp/30% Opening Movement 与 ChaosCourt 已实现 | Melody 声刃、水墙/漩涡、15% 末段、Shadow/Almagia、剧情/大厅与拍卖分红未完成；真实客户端兼容未验证 |
| Boss 技能 | 普通轮转、show 时间轴、增益、召唤、地面物、预警、环带与位移子集已实现 | 仍使用 `HitEffect` 回退，完整 EffectData 表现未移植 |
| 技能净化 | Cleanse/Cleanse2、Antidote 与 Detoxify 已接入锁定、范围与治疗命中路径 | 覆盖指定类别及 +50/+79 副本、可驱散限制与 Detoxify 持续毒免疫；真实客户端表现未验证 |
| 脚本化副本 | 12 个重建场景全部进入目录；guides、cannon、飞船巡航、远程 AOI、ride/drive、companions 与续关已实现 | 真实客户端 companion 战斗、ride 手感与显示未验证 |
| Raid trial | 6 个脚本、8 个静态 trial 的 Boss 触发、冻结圈点、阴影、spread 判定、提示、演出、buff、失败百分比伤害与清理已实现 | 其余 10 个脚本、42 个 trial 与真实客户端表现未验证 |
| 本地化与客户端数据 | 脚手架、校验和只读审计已完成 | 仓库不包含官方素材、导出数据、密钥或运行数据库 |

更细的待办见 [CONTENT_GAP.md](CONTENT_GAP.md) 与 [SCRIPTED_GAPS.md](SCRIPTED_GAPS.md)。

## v0.0.3 发布验证

| 检查 | 结果 |
| --- | --- |
| `cargo test --workspace --locked` | 1138 passed，0 failed |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过，零警告 |
| `cargo fmt --all -- --check` | 通过 |
| `cargo audit` | 通过；保留 5 条既有警告（1 条 unmaintained、4 条 yanked） |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过，零警告 |
| `cargo fmt --all -- --check` | 通过 |
| `cargo audit` | 通过；5 条既有警告（chrono 未维护与 4 个 yanked 依赖） |
| `for file in scripts/*.sh; do bash -n "$file"; done` | 通过 |
| Markdown 本地链接与 `git diff --check` | 通过 |
| `bash scripts/e2e.sh` | 通过，25 条 kill receipts；包含重启与崩溃恢复 |
| `bash scripts/e2e-party.sh` | 通过，覆盖队伍标记同步与重连恢复 |
| `bash scripts/e2e-guild.sh` | 通过，覆盖公会创建与扣费 |
| `bash scripts/e2e-dungeons.sh` | 通过；私人副本、多人 Boss、共享实例与返回路径 |

测试主要使用合成配置与加密协议机器人；真实客户端的完整显示和玩法兼容性仍需单独验证。

## 本轮验证

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过，零警告 |
| `cargo test --workspace --locked` | 1140 passed，0 failed |
| `cargo audit` | 通过；保留 5 条既有警告（1 条 unmaintained、4 条 yanked） |
| `for file in scripts/*.sh; do bash -n "$file"; done` | 通过 |
| `cargo build --locked --bin prontera-server --bin prontera-bot` | 通过 |
| `bash scripts/e2e.sh` | 通过，25 条 kill receipts；包含重启与崩溃恢复 |
| `bash scripts/e2e-dungeons.sh` | 通过；私人副本、多人 Boss、共享实例与返回路径 |
| `bash scripts/e2e-party.sh` | 通过；队伍标记、聊天、Buff 与重连恢复 |
| `bash scripts/e2e-guild.sh` | 通过；公会生命周期、邮件与之家 |
| `git diff --check` | 通过 |

本轮没有修改数据库 Schema 或 protobuf 字段。新增测试使用合成配置，仍未进行官方客户端实测。

## 本轮追平

- 按上游 `SceneEditorGuides` 解析 `m_kGuidePoints`，提供路线 ID 与有效点列。
- 按上游 `GuideWays` 在 30401/30404 同步 dungeon var 10021，步骤切换更新路线，通关发送空列表。
- `1000401` 已解锁；`1000301` 的 guides 前置条件已就绪，仍等待 ride/drive 与续关。
- 按上游 `SceneEditorGuides.Patrols` 解析 `kPatrolList`，飞船从路线首点生成并按模板速度巡航。
- 按上游 `RaidTrialsService.Cannon` 接入 CommonCannon：32702 UpperCannon、32703 QuitStatus、31102 技能授权、远程目标与冷却校验及普通战斗伤害。
- 飞船保留远程 AOI 可见性，击杀通过 dungeon var 10003 更新 `[已击杀, 总数]`；步骤推进、死亡、离场、断线和实例清理会释放炮座与巡航状态。
- `1000501` 已解锁；guides/cannon 新增 9 个自动化测试，覆盖数据解析、严格规则、远程 AOI、Maya/Airship 实际准入、炮座协议与飞船进度。
- `1000301` 已解锁；新增路线几何、alone 清 buff/重显、Vehicle 座位/3C/carry、换座/朝向、驾驶区域采样、下车延迟、续关和清理测试。
- `1022001` 已解锁；新增 companion 准入、AI/冷却/回位、AOI/不可选中、玩家优先索敌、击杀信用、怪物反击、死亡不复活与清理测试。
- Nasha raid trial 已接入；新增目录/技能排除、Boss 生成入口、type-4 圈点、倒计时、AOI 重同步、成功/失败判定、中断与缺数据失败关闭测试。
- raid trial 静态规则已扩展到 Maya、Osiris、Pharaoh、Orc Hero 与 Baphomet；新增动态坐标 actor placement、per-trial 重复调度、shelter 阴影几何、spread 标记去重与 mark buff 清理测试。
- Melody 30% 新增阶段启动/重试/重启、三轮音符、红蓝形态、同色移除、异色击退、剩余爆炸、重连补发与 Boss 隐藏/重建回归测试。
- ChaosCourt 新增场景单位、70%/40% 地板、跳阶段、最终阶段演出、预警数据、音符颜色伤害/触碰破坏/剩余爆炸、脚本单位伤害隔离与清理回归测试。
- 技能净化按上游 `SkillCleanse` 规则接入：锁定、范围和治疗命中均移除匹配的负面 Buff，保留不可驱散控制与无关类别；Detoxify 清除不可驱散的毒类副本，并在 Buff 存续期间拒绝外部毒伤害。
- 首章任务补齐根任务退役前置、type 18 自动接受、装备品质目标、提交材料原子扣除与严格后代职业转职判定；场景 `m_kTaskPoints` 并入地图点集和任务 NPC 距离校验。
- 对导出中缺失几何的主线客户端剧情对话使用严格身份回退；审计区分客户端/服务器动作，UI 追踪动作与追踪点缺失仅保留告警，不再误判服务端不支持。

## 上一轮清理

- 删除未使用的 IPv6 占位函数、市场/护送/战争机器旧适配器及无用常量。
- 将仅供测试使用的 caravan、war machine 和 campfire protobuf 辅助函数标记为 `#[cfg(test)]`，不再进入生产编译。
- 移除模块级和函数级失效的 `dead_code` 抑制；清理后严格 Clippy 保持零警告。
- 修正 README、路线图和 parity 文档中的 Schema 版本、失效链接、过期任务描述与断裂项目符号。

本轮 ride/drive 与首章任务增量没有修改数据库 Schema 或 protobuf 字段。

按上游 113 个领域 Service 根等权统计，Prontera 当前为 18 个主路径覆盖、50 个部分覆盖、45 个缺失，粗粒度功能覆盖率约 38.1%。该指标只表示功能清单广度，不代表代码质量或客户端兼容率。

## 后续优先

1. 补齐首章真实客户端追踪点与任务材料来源，完成真机 walkthrough。
2. 补 Rift 三客户端加密 Boss/奖励 E2E，验证多人 readiness、私有房间、结算与重启补发。
3. 完成 Mock Battle 战场生成与计分，或继续明确维持非可玩壳。
4. 对齐 Guild Challenge 后续增量：Melody 声刃、水墙/漩涡与 15% 末段，再补剧情/大厅和拍卖分红。
5. 按 `SCRIPTED_GAPS.md` 继续补齐 raid trial 移动/组合规则与占位/击杀规则，再将 tower 作为独立系统切片。

## 结构债

- `crates/ro3-world/src/lib.rs` 仍约 4.4 万行，`crates/ro3-bot/src/main.rs` 约 1.1 万行，后续可按世界状态、协议路由和测试夹具逐步拆分。
- 本轮为避免大规模行为回归，没有进行跨模块重构；当前清理仅删除确认无调用项的代码和测试专用生产编译代码。
