# Prontera

Prontera 是面向 *Ragnarok Online 3: Genesis* 协议的独立 Rust 游戏服务端（`v0.0.2`），包含 HTTP 登录与运维接口、MicroGate、GameGate、单线程权威世界模拟循环、SQLite WAL 持久化以及无头协议测试机器人。

本仓库仅包含服务端源码、测试与本地化脚手架，**不包含**官方客户端、美术资源、配置表导出、密钥文件、运行数据库或任何游戏原文/译文。

## v0.0.2 亮点

- 12 个 crate 组成的模块化 Rust 工作区，主服务端输出单一可执行文件 `prontera-server`，测试机器人输出 `prontera-bot`。
- OnePiece/Rift 权威运行时：公共地图石柱、轮次 tracker、队伍 ready check、私有 Boss 房间、超时/团灭与持久化奖励。
- Ilmata/Guild Challenge 子集：公会管理、权威单场景战斗、Whale 跨场景迁移与鲸背战斗、Melody 90% Harp/Lope。
- Bonus Time 与生活职业：野外计时/奖励池、生活职业切换与配方学习、锻造、生活称号与技能修正。
- 脚本化副本目录从 9/12 提升到 11/12，新增 seek、shelter、slide/shuffle、guides、cannon、飞船巡航与远程 AOI。
- 首章 `101000 → 102016` 共 24 个任务形成服务端闭环，并覆盖到首次转职 `1000 → 1100`。
- 数据库 Schema 升级至 v58，启动时自动迁移；升级前请备份 `prontera.db`。完整变更见 [CHANGELOG.md](CHANGELOG.md)。

## 功能概览

- **账号与会话**：HTTP SDK 登录与区服列表、RSA/zlib/RC4 加密握手、创角/选角、心跳、断线保存、同角色静音重连与优雅排空停机。
- **世界与导航**：空间 AOI（60m 进入 / 68m 离开 / 149 实体上限）、场景成员同步、NPC 与怪物加载、导航网格高度吸附与行走校验（`enforce` / `log` / `off`）、传送与 Kafra 旅行、怪物游荡/仇恨/追击/攻击/死亡/刷新。
- **角色与成长**：配置表驱动属性管线、加点方案、Base/Job 经验与等级上限、转职进阶、技能书/学习/技能栏、功能开放条件、天赋方案与战力计算。
- **战斗与副本**：普攻、单体/范围伤害与治疗、吟唱与冷却、Buff/Debuff、护盾、周期伤害与治疗、光环与控制状态；支持单人/组队副本实例、波次刷怪、多 Boss 初始化与脚本化步骤子集。
- **经济与装备**：货币与掉落、道具使用/合成/分解、装备穿戴/鉴定/强化/精炼/制造/附魔、装备方案、卡牌镶嵌/升级/方案、NPC 商店与奖励盒。
- **社交与公会**：地图/队伍/私聊/离线消息补发、五人队伍、好友、公会流程（创建/审批/邀请/权限/日志/科技/建筑/公会之家/召集/篝火/商队/黑市/联赛结算）、邮件与全员群发。
- **生活与日常**：MVP 基础奖励与共享奖励池、七日签到与每日活跃、Bonus Time 野外计时/奖励池/怪物记录/快照、vigor 限制状态、生活职业切换/配方学习/锻造、生活称号与技能修正、活力药剂、魔法食物永久属性与季节重置、采集学习、RefreshInfo 采集节点/小游戏与每日计数同步。
- **副本与活动**：OnePiece/Rift 公共地图石柱、轮次 tracker、队伍 ready check、私有 Boss 房间、超时/团灭与持久化奖励；Mock Battle 活动阶段/报名/取消与 5070 战绩资料壳；Ilmata/Guild Challenge 可用性、公会管理、权威单场景战斗/结算、个人阶段奖励与 103014 参与任务；Whale 跨场景迁移、70%/40% 逃脱与准备动作、Boss 血量保持、炮台/钩索登背、鲸背速射炮台、鲸背水母/阿尔玛吉亚嘴/飞艇召唤/精英脚本、鲸背云爆/追踪、Boss 单体/圆形/扇形/矩形普通轮转、show 定时多段伤害与自我/敌意增益、怪物召唤/自爆/清理与地面物/到期 blast、服务器地面预警与分段环带、Boss 冲锋/击退/勾拉、Melody 血量阶段守卫、90% Harp/Lope 与 Boss 条、阶段任务链与滑道/Lope。
- **领土与战备**：区域层级与阶段时钟、持久归属、拍卖/自动竞价、战斗队列、据点占领、战争机器/载具/炮弹/残骸、赛季荣耀榜单与护送运行时。
- **运维与工具**：SQLite WAL（`synchronous=FULL`）与提交后回复、`/prontera/status`、`/prontera/metrics`、`/prontera/online`、本地化覆盖层校验与导出工具（`l10n`）、无头测试客户端 `prontera-bot` 及 E2E 脚本集。

当前进度与验证边界见 [docs/PROJECT_STATUS.md](docs/PROJECT_STATUS.md)，发布记录见 [CHANGELOG.md](CHANGELOG.md)，与 ro3emu 的完整度对比见 [docs/RO3EMU_PARITY_2026-12-22.md](docs/RO3EMU_PARITY_2026-12-22.md)。设计细节见 [docs/architecture.md](docs/architecture.md) 与 [docs/protocol.md](docs/protocol.md)，内容缺口见 [docs/CONTENT_GAP.md](docs/CONTENT_GAP.md) 与 [docs/SCRIPTED_GAPS.md](docs/SCRIPTED_GAPS.md)。

## 工作区结构

| Crate | 说明 |
| --- | --- |
| `ro3-proto` | Phonest 与游戏协议消息定义 |
| `ro3-crypto` | RSA 握手、zlib 压缩与 RC4 流加密 |
| `ro3-private-files` | 私钥与敏感运行文件权限保护 |
| `ro3-net` | TCP 帧编解码、背压、会话与网络计数器 |
| `ro3-metrics` | 固定直方图与消息指标快照 |
| `ro3-db` | SQLite WAL 持久化与 Schema 迁移（v58） |
| `ro3-data` | 游戏配置表、场景编辑器、导航网格、本地化覆盖层与 `l10n` 工具 |
| `ro3-http` | 登录、区服列表、公钥分发与运维 HTTP 接口 |
| `ro3-micro` | MicroGate（邮件、社交、排行榜等微服务） |
| `ro3-world` | GameGate 与单线程权威世界模拟循环 |
| `ro3-server` | 主服务端可执行文件 `prontera-server` |
| `ro3-bot` | 端到端协议测试机器人 `prontera-bot` |

## 快速开始

### 1. 环境要求

- Rust `1.85` 或更高版本。
- 可选：导出的客户端配置与导航数据目录（`game_data_dir`），布局为 `<dir>/config/*.json`、`<dir>/sceneeditor/*.json`、`<dir>/nav/*.bytes`。缺省时服务端仍可启动并运行基础功能。

### 2. 构建

```bash
cargo build --release --bin prontera-server --bin prontera-bot
```

产物位于 `target/release/prontera-server` 与 `target/release/prontera-bot`。

### 3. 配置

```bash
cp prontera.example.toml prontera.toml
```

主要配置段（全部可选，缺省使用默认值）：

- `[server]`：`bind`、`public_host`、`http_port`（`5380`）、`micro_port`（`20000`）、`game_port`（`33100`）、`data_dir`（存放 `prontera.db` 与 RSA 密钥）、`game_data_dir`、`drain_timeout_seconds`。
- `[cluster]`：`id`、`name`（`"Prontera"`）、`area`、`area_name`、`big_area`（`168`）、`utc_offset_seconds`、`tz`。
- `[accounts]`：`allow_registration`、`max_roles`、`login_attempts_per_minute`、`operator_token`（启用受保护运维接口）。
- `[world]`：`reconnect_grace_seconds`、`tick_ms`、`position_save_seconds`、`walk_check`（`enforce` / `log` / `off`）、`guild_founding`、`guild_blocked_words`。
- `[localization]`：`locale`（如 `"zh-CN"`）、`dir`（包含 `<locale>/text.json` 的外部目录）。

### 4. 启动

```bash
RUST_LOG=info ./target/release/prontera-server --config prontera.toml
```

首次启动会在 `data_dir` 自动生成 `prontera.db` 与 `gate_rsa_private.pem` / `gate_rsa_public.pem`。

## HTTP 接口

| 方法 | 路径 | 权限 | 说明 |
| --- | --- | --- | --- |
| `GET` | `/prontera/gate-key.pem` | 公开 | 返回 Gate RSA 公钥（PKCS#1 PEM） |
| `GET` | `/prontera/status` | 公开 | 返回当前在线玩家数 |
| `GET` | `/prontera/online` | 运维 | 仅限回环地址、无代理转发头且 `x-prontera-operator` 匹配 |
| `GET` | `/prontera/metrics` | 运维 | 导出 TCP 帧、世界消息与数据库指标快照 |
| `POST` | `/prontera/mail/system` | 运维 | 发放系统邮件（`PRONTERA_OPERATOR_TOKEN` 或 `--mail-operator-token`） |

## 本地化脚手架

仓库内 `localization/zh-CN/text.json` 为 `{}` 空脚手架，不包含游戏原文或译文。说明见 [localization/README.md](localization/README.md)。

可通过外部目录校验并生成展示覆盖层：

```bash
cargo run -p ro3-data --bin l10n -- \
  --base /path/to/exported-data \
  --pack /path/to/localization \
  --locale zh-CN \
  --out /tmp/prontera-l10n-out
```

## 测试

```bash
# 全量单元与集成测试
cargo test --workspace

# 静态检查
cargo clippy --workspace --all-targets -- -D warnings

# 端到端脚本（需先构建 debug 二进制）
cargo build --bin prontera-server --bin prontera-bot
bash scripts/e2e.sh
```

## 许可

本项目基于 [GPL-3.0-or-later](LICENSE) 许可发布。请勿提交或分发受版权保护的官方客户端资源、导出数据、本地配置、数据库文件或私钥。
