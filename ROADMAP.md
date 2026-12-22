# Prontera 路线图

当前进度与验证结果见 [docs/PROJECT_STATUS.md](docs/PROJECT_STATUS.md)。

## v0.0.1（已完成）

- 完成 `Prontera` 独立服务端仓库整理，统一二进制、配置、数据库与 HTTP 路由命名（`prontera-server` / `prontera-bot` / `prontera.toml` / `prontera.db` / `/prontera/*`）。
- HTTP 登录与运维面、MicroGate、GameGate、单线程权威世界模拟循环与 SQLite WAL（当前 Schema v58）完整链路。
- 玩家角色 ID 自增下限隔离（`100_000_001`）、怪物刷怪导航高度吸附与重连任务快照增量同步。
- 本地化展示覆盖层加载、占位符校验与 `l10n` 工具链。

## 后续里程碑

### 稳定性与可观测性

- 补充 `/prontera/metrics` 中的异常移动与反作弊计数器。
- 细化关键协议路径的延迟分位监控与慢 tick 告警。
- 完善 `prontera-bot` 长稳压测与断线重连回归矩阵。

### 玩法内容补齐

- 持续补全剩余脚本化副本遭遇与分支事件（见 [docs/SCRIPTED_GAPS.md](docs/SCRIPTED_GAPS.md)）。
- 完善攻城、阵营世界与联赛权威比分生产流程。
- 补齐剩余角色、公会与活动细节缺口（见 [docs/CONTENT_GAP.md](docs/CONTENT_GAP.md)）。

### 工程化与发布

- 增加多平台构建与 Release 自动化流程（Linux `x86_64` / macOS `arm64` / Windows `x86_64`）。
- 完善配置校验与启动自检错误信息。
- 完善运维文档、备份恢复流程与数据库迁移回归测试。
