# Prontera 路线图

当前进度与验证结果见 [docs/PROJECT_STATUS.md](docs/PROJECT_STATUS.md)。

## v0.0.1（已完成）

- 完成 `Prontera` 独立服务端仓库整理，统一二进制、配置、数据库与 HTTP 路由命名（`prontera-server` / `prontera-bot` / `prontera.toml` / `prontera.db` / `/prontera/*`）。
- HTTP 登录与运维面、MicroGate、GameGate、单线程权威世界模拟循环与 SQLite WAL（当前 Schema v58）完整链路。
- 玩家角色 ID 自增下限隔离（`100_000_001`）、怪物刷怪导航高度吸附与重连任务快照增量同步。
- 本地化展示覆盖层加载、占位符校验与 `l10n` 工具链。

## v0.0.2（已完成）

- OnePiece/Rift 权威公共地图、队伍 ready check、私有 Boss 房间与持久化奖励。
- Ilmata/Guild Challenge 管理、单场景战斗、Whale 迁移/鲸背战斗与 Melody 90% Harp/Lope。
- Bonus Time、生活职业、锻造、生活称号与技能修正。
- 脚本化副本目录扩展至 11/12，补齐 seek、shelter、slide/shuffle、guides、cannon 与飞船巡航。
- 首章 24 个任务服务端闭环与首次转职覆盖，数据库 Schema 升级至 v58。
- 完善 ro3emu 对比、内容缺口清单与加密 E2E 回归， workspace 测试达到 1099 个。

## v0.0.3（已完成）

- 修复公会创建未按客户端展示材料扣费的问题，并保留旧配置回退。
- 补齐 42015 队伍标记的 10 槽处理、成员同步与重连恢复。
- 补齐 43009 野外 MVP 简报的全部配置项、存活状态与复活倒计时。
- 接入仓库安全与维护工作流：CI、Dependabot、依赖审计和 Secret Scanning。
- workspace 测试达到 1103 个；格式、Clippy、依赖审计、主 E2E、队伍 E2E 与公会 E2E 均通过。

## v0.0.4（已完成）

- 脚本化副本目录达到 **12/12**（补齐 `1022001` 同伴 AI、`1000301` 骑乘/驾驶与续关），并接入技能净化（`Cleanse` / `Cleanse2`、`Antidote`、`Detoxify`）。
- 完整接入 Raid trial 全目录（16 脚本 / 50 trial / 12 规则）、Ilmata/Guild Challenge（Melody P2–P3 & 30% Opening Movement、ChaosCourt 三阶段、剧情与持久拍卖）。
- 接入 Tower（楼层/宠物编队战斗）、Valhalla、Realm、Training、**Mock Battle 40v40 战场**与 **Survivor 百人逃杀**服务端核心闭环。
- 接入礼物码、玩家市场、摆摊、普通副本/联赛拍卖生产链、外观与职业专精、通用宠物/图腾/Emblem/Paragon、酒馆、冒险团与语音消息，数据库 Schema 升级至 **v70**。
- 许可证选项由 MIT 更新为 MITNC-1.0（双许可：`GPL-3.0-or-later OR MITNC-1.0`）。
- 落地五路并行跨端 CI（含 `macos-15` / `windows-latest`）、打 Tag 自动发布 **Linux `x86_64` / macOS `aarch64` / Windows `x86_64`** 三端发行包与每周云端 E2E 回归，并修复 Windows 下 `ro3-private-files` 编译问题。
- 全面刷新并美化 `README.md`、`CHANGELOG.md` 与 `ROADMAP.md`。

## v0.0.5（已完成）

- **P0 架构止血（PR #19）**：`ro3-world/src/lib.rs` 瘦身 **96.2%**（52,825 → 2,008 行）拆分为 15 个职责清晰的子模块，将 `LoopState` 30 个内部字段收拢为 5 个子结构体；全服务端清零 389 处生产 `.unwrap()` 与 150+ 处高危下标访问；引入 `Clock` 虚拟时钟抽象（`clock.rs`）根治 `guild_challenge_tests.rs` 全部 5 处墙钟抖动。
- **P1 并发与性能优化（PR #20）**：落地 `SpatialGrid` 空间网格 AOI（68m 单元桶索引）与 `BinaryHeap` `O(N log N)` 玩家上限重平衡，重构场景级批量视野刷新并采用 `Bytes` 零拷贝广播；落地按角色保序合并、64 并发限流的非阻塞异步持久化管线 `AsyncCheckpointQueue`，消除 50ms 世界循环上的串行 fsync 阻塞。
- **可观测性与验证**：通过 `WorldMetricsSnapshot` 与 `/prontera/metrics` 导出 8 项慢 Tick 及异步持久化核心指标，新增 8 项网格/并发持久化/指标单元测试；数据库 Schema 保持 **v70**，从 `v0.0.4` 平滑升级无迁移成本。

## main 已合入（v0.0.5 之后）

- **P2 可观测性与启动校验加固（PR #23，`67f1904`，`main` 6/6 CI 通过）**：
  - `/prontera/metrics` 增量导出行走拒绝分原因计数器（`walk_refused_*` 与 `walk_refused_log_only`）、36 桶 `world.tick_duration_ms` 延迟直方图、限流慢 Tick 告警计数器与顶层 `alerts` 摘要。
  - `ro3-server` 补全启动配置边界/端口唯一性校验、回退模式告警与脱敏启动摘要（不记录 `operator_token`）。
  - 修复 `reconnect_tests.rs` 两处调度竞态（未改动 `gate.rs`）。

- **异常移动与反作弊计数器扩展（PR #24，`b567b42`，`main` 6/6 CI 通过）**：
  - `ro3-http` 新增无锁 `HttpMetrics` / `HttpMetricsSnapshot`（8 项登录/礼品码/运维拒绝计数，`operator_denied` 独立于 `.world`/`.inbound`/`.outbound`）。
  - `ro3-world` 新增 8 项异常移动与网关滥用计数（`walk_dropped_*`、`gate_*`）。
  - `ro3-server` 在 `/prontera/metrics` 增量导出顶层 `http` 与 `anticheat` 汇总（`gate_abuse_total` 排除 `gate_reconnect_rate_limited` 避免双重计数）；`scripts/e2e-metrics.sh` 修复 50ms tick 推进误报并补齐代数恒等式断言。

## 后续里程碑

### 稳定性与可观测性

- 补齐剩余 3 个反作弊候选埋点（`skill_cast_cooldown_refused`、`ride_invalid_face_refused`、`vehicle_out_of_range_refused` 与 `anticheat.action_abuse_total`）、加固 `scripts/e2e-mail.sh` 校验、升级 `actions/checkout` `v7.0.1` / `actions/cache` `v6.1.0`（Node 24），并将 CI `Check (macos)` 迁至 `macos-15-intel` 加两级 PR 路径门禁（`fix/p0-p1-e2e-observability` 进行中，待 CI 验证、尚未合入 `main`）。
- 后续 E2E 与工作流审计项（暂未改动）：其他脚本运行中可写 SQLite 连接（`e2e-private-chat.sh`、`e2e-dungeons.sh`、`e2e-guild.sh`、`e2e-shop.sh`）、GNU `sed -i -e`（`e2e-shutdown.sh:80`），以及 `release.yml` 中 `actions/upload-artifact` / `actions/download-artifact` 的 Node 24 升级。
- 细化关键协议路径的延迟分位监控（世界 Tick 直方图与限流慢 Tick 告警已随 PR #23 合入）。
- 完善 `prontera-bot` 长稳压测与断线重连回归矩阵。

### 玩法内容补齐

- 持续补全剩余脚本化副本遭遇与分支事件（见 [docs/SCRIPTED_GAPS.md](docs/SCRIPTED_GAPS.md)）。
- 完善攻城、阵营世界与联赛权威比分生产流程。
- 补齐剩余角色、公会与活动细节缺口（见 [docs/CONTENT_GAP.md](docs/CONTENT_GAP.md)）。

### 工程化与发布

- 持续完善配置校验与启动自检错误信息（基础边界与端口冲突校验已随 PR #23 合入）。
- 运维监控、备份恢复与发版操作手册已新增 [docs/OPERATIONS.md](docs/OPERATIONS.md)；后续持续补充数据库迁移回归测试。
