<div align="center">

# Prontera

**Ragnarok Online 3: Genesis 协议的独立 Rust 游戏服务端**

[![Release](https://img.shields.io/github/v/release/Cnkore007/Prontera?style=flat-square&color=2ea44f)](https://github.com/Cnkore007/Prontera/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/Cnkore007/Prontera/ci.yml?branch=main&label=CI&style=flat-square)](https://github.com/Cnkore007/Prontera/actions/workflows/ci.yml)
[![Release Pipeline](https://img.shields.io/github/actions/workflow/status/Cnkore007/Prontera/release.yml?label=Release%20Build&style=flat-square)](https://github.com/Cnkore007/Prontera/actions/workflows/release.yml)
[![Platforms](https://img.shields.io/badge/Platforms-Linux%20%7C%20macOS%20%7C%20Windows-555555?style=flat-square)](https://github.com/Cnkore007/Prontera/releases)
[![Rust 1.89+](https://img.shields.io/badge/Rust-1.89%2B-orange?style=flat-square)](https://www.rust-lang.org/)
[![License](https://img.shields.io/badge/License-GPL--3.0--or--later%20%7C%20MITNC--1.0-blue?style=flat-square)](LICENSE)
[![Issues](https://img.shields.io/github/issues/Cnkore007/Prontera?style=flat-square)](https://github.com/Cnkore007/Prontera/issues)

[核心亮点](#-v005-核心亮点) · [系统架构](#-系统架构) · [快速开始](#-快速开始) · [功能全景](#-功能全景) · [云端自动化](#-测试与云端自动化) · [文档](#-文档)

</div>

> [!IMPORTANT]
> 本仓库仅包含服务端源码、测试与本地化脚手架，**不包含**官方客户端、美术资源、配置表导出、密钥文件、运行数据库或任何游戏原文/译文。

---

## ✨ v0.0.5 核心亮点

| 模块 | 主要能力 |
| --- | --- |
| **架构止血（P0）** | `ro3-world/src/lib.rs` 瘦身 **96.2%**（52,825 → 2,008 行）拆分为 15 个高内聚子模块、`LoopState` 收拢 5 个内部子结构体；全服务端生产 `.unwrap()` 归零（消除 389 处 `.unwrap()` 与 150+ 处高危下标）；新增 `Clock` 虚拟时钟抽象根治测试墙钟抖动 |
| **并发与性能（P1）** | 引入 `SpatialGrid` 空间网格 AOI 与 `O(N log N)` `BinaryHeap` 玩家上限重平衡、场景级批量视野刷新与 `Bytes` 零拷贝广播；新增按角色保序合并的非阻塞异步持久化管线 `AsyncCheckpointQueue`（64 并发写盘）；`/prontera/metrics` 导出 8 项慢 Tick 与异步持久化指标 |
| **核心与存储** | 12-crate 模块化 Rust workspace，输出 `prontera-server` 与 `prontera-bot`；SQLite WAL 保持 **Schema v70**（从 `v0.0.4` 升级无 Schema 变更，低版本启动时自动迁移） |
| **团队本与 Raid** | 16/16 Raid 脚本与 50 个 Trial 全目录接入（12 种规则、连线/引信/波次/组合回放）；**Ilmata / Guild Challenge** 完整闭环（Whale 迁移/鲸背战、Melody P2–P3 与 30% Opening Movement、ChaosCourt 三阶段、成员剧情与持久拍卖） |
| **副本与大型竞技** | 脚本化副本 **12/12** 全目录接入（含同伴 AI、骑乘/驾驶与续关）；**Tower**（楼层与宠物编队）、**Valhalla**、**Realm**、**Training** 闭环；新增 **Mock Battle 40v40 战场**与 **Survivor 百人逃杀** |
| **经济与社交成长** | 玩家市场、摆摊、礼物码、普通副本与公会联赛拍卖生产链、外观与职业专精、通用宠物/图腾/Emblem/Paragon、酒馆、冒险团与语音消息 |
| **战斗与技能净化** | 支持 `Cleanse` / `Cleanse2`、`Antidote`、`Detoxify` 净化与毒免疫规则；10 槽队伍标记、公会创建展示材料扣费与野外 MVP 简报完整同步 |
| **跨端云端工程** | GitHub Actions 五路并行 CI（含 `macos-15-intel` / `windows-latest` 跨端编译检查）、推送 `v*` 标签自动发布 **Linux `x86_64` / macOS `aarch64` / Windows `x86_64`** 三端发行包、每周定时云端 E2E 回归 |

> 完整变更与验证边界见 [CHANGELOG.md](CHANGELOG.md) 与 [docs/PROJECT_STATUS.md](docs/PROJECT_STATUS.md)。

## 🧭 系统架构

```mermaid
flowchart LR
    Client["RO3 Client / prontera-bot"] -->|HTTP SDK · 5380| HTTP["ro3-http"]
    Client -->|MicroGate · 20000| Micro["ro3-micro"]
    Client -->|GameGate · 33100| World["ro3-world"]
    HTTP --> DB[("SQLite WAL · schema v70")]
    Micro --> DB
    World --> DB
    World --> Data["ro3-data"]
    Data --> Config["配置表 / 导航 / 本地化"]
```

- **`ro3-world`**：单线程权威世界模拟循环（15 个模块化子模块、`SpatialGrid` 空间网格 AOI、`Clock` 虚拟时钟与 `AsyncCheckpointQueue` 按角色非阻塞异步持久化），负责场景、战斗、NPC、任务、副本、竞技与社交状态。
- **`ro3-db`**：SQLite WAL 持久化、提交后回复与启动时 Schema v70 自动迁移。
- **`ro3-net` / `ro3-proto` / `ro3-crypto` / `ro3-private-files`**：TCP 帧、协议消息、RSA/zlib/RC4 握手及跨平台（Linux / macOS / Windows）敏感文件权限保护。
- **`ro3-bot` 与 `scripts/e2e*.sh`**：无头协议机器人与启动/重连/停机/玩法端到端回归。

## 🚀 快速开始

> [!WARNING]
> - 若从 `v0.0.3`（Schema v58）升级至 `v0.0.4+`（Schema v70），启动服务前请先备份现有 `prontera.db` 及相关 `-wal` / `-shm` 文件。
> - 从 `v0.0.4` 升级至 `v0.0.5` **无 Schema 变更**（保持 Schema v70），可直接平滑替换可执行文件。

### 方式一：下载预编译三端发行包（推荐）

前往 [GitHub Releases](https://github.com/Cnkore007/Prontera/releases) 下载对应平台压缩包，并使用同页的 `.sha256` 或 `SHA256SUMS.txt` 校验完整性：

- **Linux**：`prontera-v0.0.5-linux-x86_64.zip`
- **macOS (Apple Silicon)**：`prontera-v0.0.5-macos-aarch64.zip`
- **Windows**：`prontera-v0.0.5-windows-x86_64.zip`

解压后将 `prontera.example.toml` 复制为 `prontera.toml`，按需修改配置即可启动。

### 方式二：从源码构建

**环境要求**：Rust `1.89` 或更高版本；可选导出客户端配置与导航数据目录（`game_data_dir`），布局为 `<dir>/config/*.json`、`<dir>/sceneeditor/*.json`、`<dir>/nav/*.bytes`（缺省时服务端仍可启动并运行基础功能）。

```bash
cargo build --release --locked --bin prontera-server --bin prontera-bot
```

产物位于 `target/release/prontera-server` 与 `target/release/prontera-bot`（Windows 下为 `.exe`）。

### 配置与启动

```bash
cp prontera.example.toml prontera.toml
RUST_LOG=info ./target/release/prontera-server --config prontera.toml
```

主要配置段（全部可选，缺省使用默认值）：

| 配置段 | 常用项 |
| --- | --- |
| `[server]` | `bind`、`public_host`、`http_port`（`5380`）、`micro_port`（`20000`）、`game_port`（`33100`）、`data_dir`、`game_data_dir`、`drain_timeout_seconds` |
| `[cluster]` | `id`、`name`、`area`、`area_name`、`big_area`、`utc_offset_seconds`、`tz` |
| `[accounts]` | `allow_registration`、`max_roles`、`login_attempts_per_minute`、`operator_token` |
| `[world]` | `reconnect_grace_seconds`、`tick_ms`、`position_save_seconds`、`walk_check`、`guild_founding`、`guild_blocked_words` |
| `[localization]` | `locale`、`dir` |

首次启动会在 `data_dir` 自动生成 `prontera.db` 与 `gate_rsa_private.pem` / `gate_rsa_public.pem`。

## 🧩 工作区结构

| Crate | 说明 |
| --- | --- |
| `ro3-proto` | Phonest 与游戏协议消息定义 |
| `ro3-crypto` | RSA 握手、zlib 压缩与 RC4 流加密 |
| `ro3-private-files` | 私钥与敏感运行文件的跨平台（Linux / macOS / Windows）权限保护 |
| `ro3-net` | TCP 帧编解码、背压、会话与网络计数器 |
| `ro3-metrics` | 固定直方图与消息指标快照 |
| `ro3-db` | SQLite WAL 持久化与 Schema 自动迁移（v70） |
| `ro3-data` | 游戏配置表、场景编辑器、导航网格、本地化覆盖层与 `l10n` 工具 |
| `ro3-http` | 登录、区服列表、公钥分发与运维 HTTP 接口 |
| `ro3-micro` | MicroGate（邮件、社交、排行榜等微服务） |
| `ro3-world` | GameGate 与单线程权威世界模拟循环 |
| `ro3-server` | 主服务端可执行文件 `prontera-server` |
| `ro3-bot` | 端到端协议测试机器人 `prontera-bot` |

## 🎮 功能全景

<details>
<summary>展开完整功能清单</summary>

- **账号与会话**：HTTP SDK 登录与区服列表、RSA/zlib/RC4 加密握手、创角/选角、心跳、断线保存、同角色静音重连与优雅排空停机。
- **世界与导航**：`SpatialGrid` 空间网格 AOI（60m 进入 / 68m 离开 / 149 实体上限、`O(N log N)` 重平衡与 `Bytes` 零拷贝广播）、场景成员同步、NPC 与怪物加载、导航网格高度吸附与行走校验（`enforce` / `log` / `off`）、传送与 Kafra 旅行、怪物游荡/仇恨/追击/攻击/死亡/刷新。
- **角色与成长**：配置表驱动属性管线、加点方案、Base/Job 经验与等级上限、转职进阶、技能书/学习/技能栏、功能开放条件、天赋方案、外观与职业专精、通用宠物/图腾/Emblem/Paragon 与战力计算。
- **战斗与技能**：普攻、单体/范围伤害与治疗、吟唱与冷却、Buff/Debuff、护盾、周期伤害与治疗、光环、控制状态及技能净化（`Cleanse` / `Cleanse2`、`Antidote`、`Detoxify` 与毒免疫）。
- **副本与大型玩法**：
  - 新手首章 `101000 → 102016` 共 24 个任务服务端闭环与首次转职。
  - 脚本化副本 **12/12** 全目录（seek、shelter、slide/shuffle、guides、cannon、飞船巡航、远程 AOI、ride/drive、companions 与场景续关）。
  - Raid trial **16 脚本 / 50 trial / 12 规则** 全目录接入（含移动扫掠、连线、引信、波次、冲锋与组合回放）。
  - **OnePiece / Rift** 权威运行时与 **Ilmata / Guild Challenge** 完整闭环（Whale、Melody P2–P3 与 30% Opening Movement、ChaosCourt 三阶段、剧情门禁、Kafra 续关与持久拍卖）。
  - **Tower**（楼层/宠物编队战斗/首通奖励）、**Valhalla**（挑战/祈祷）、**Realm**（准备/共享复活/荣誉）、**Training**（倒数/DPS 奖励）。
  - **Mock Battle** 40v40 战场（准备/主战/决战、Madogear 载具、计分结算）与 **Survivor** 百人逃杀（毒圈/物资/复活/ID 卡/段位结算）。
- **经济与装备**：货币与掉落、道具使用/合成/分解、装备穿戴/鉴定/强化/精炼/制造/附魔、装备方案、卡牌镶嵌/升级/方案、NPC 商店、奖励盒、礼物码、玩家市场、摆摊与普通副本/公会联赛拍卖生产链。
- **社交与公会**：地图/队伍/私聊/语音消息/离线补发、五人队伍与 10 槽队伍标记、好友、酒馆、冒险团、公会全流程（创建按 `GuildCreateCostShow` 扣费、审批/邀请/权限/日志/科技/建筑/公会之家/召集/篝火/商队/黑市/联赛结算）、邮件与全员群发。
- **生活与日常**：MVP 基础奖励与共享奖励池、野外 MVP 存活与复活倒计时简报、七日签到与每日活跃、Bonus Time、vigor 限制状态、生活职业切换/配方学习/锻造、生活称号与技能修正、活力药剂、魔法食物与采集节点/小游戏同步。
- **领土与战备**：区域层级与阶段时钟、持久归属、拍卖/自动竞价、战斗队列、据点占领、战争机器/载具/炮弹/残骸、赛季荣耀榜单与护送运行时。
- **运维与工具**：SQLite WAL（`synchronous=FULL`）、`AsyncCheckpointQueue` 按角色保序非阻塞异步持久化与提交后回复、`/prontera/status`、`/prontera/metrics`（含 8 项慢 Tick 与异步持久化指标）、`/prontera/online`、本地化工具 `l10n`、无头测试机器人 `prontera-bot` 及 E2E 脚本集。

</details>

## 🔌 HTTP 接口

| 方法 | 路径 | 权限 | 说明 |
| --- | --- | --- | --- |
| `GET` | `/prontera/gate-key.pem` | 公开 | 返回 Gate RSA 公钥（PKCS#1 PEM） |
| `GET` | `/prontera/status` | 公开 | 返回当前在线玩家数 |
| `GET` | `/prontera/online` | 运维 | 仅限回环地址、无代理转发头且 `x-prontera-operator` 匹配 |
| `GET` | `/prontera/metrics` | 运维 | 导出 TCP 帧、世界消息、慢 Tick / 异步持久化与数据库指标快照 |
| `POST` | `/prontera/mail/system` | 运维 | 发放系统邮件（`PRONTERA_OPERATOR_TOKEN` 或 `--mail-operator-token`） |

## 🌍 本地化脚手架

仓库内 `localization/zh-CN/text.json` 为 `{}` 空脚手架，不包含游戏原文或译文。说明见 [localization/README.md](localization/README.md)。

可通过外部目录校验并生成展示覆盖层：

```bash
cargo run -p ro3-data --bin l10n -- \
  --base /path/to/exported-data \
  --pack /path/to/localization \
  --locale zh-CN \
  --out /tmp/prontera-l10n-out
```

## 🧪 测试与云端自动化

### 云端工作流（GitHub Actions）

| 工作流 | 触发方式 | 职责 |
| --- | --- | --- |
| [ci.yml](.github/workflows/ci.yml) | Push `main` / PR / 手动 | `Lint & Audit`、`MSRV 1.89 Check`、`test`、`Check (macos)`（`macos-15-intel`）、`Check (windows-latest)` |
| [release.yml](.github/workflows/release.yml) | 推送 `v*` 标签 / 手动试编 | 校验通过后并行构建 Linux `x86_64`、macOS `aarch64`、Windows `x86_64` 压缩包，生成 `.sha256`、`SHA256SUMS.txt` 并发布 GitHub Release |
| [e2e.yml](.github/workflows/e2e.yml) | 每周一 03:00 (CST) / 手动 | 在云端执行 `scripts/test-e2e-log.sh` 及全套或指定 `scripts/e2e*.sh` 回归 |

PR 路径门禁分两级：`Check (windows-latest)` 在仅改根目录/ `docs/` 下 Markdown 或 `scripts/` 顶层 Shell 脚本时跳过；`Check (macos)`（运行于独立的 `macos-15-intel` 池，规避 Apple Silicon 池排队超时）在 PR 仅改与 macOS 无关的代码时跳过，涉及 `Cargo.toml` / `Cargo.lock` / `build.rs` / `ro3-private-files` / `ro3-data` / CI 工作流或 `target_os` 等系统相关 diff 时必跑。推送到 `main` 或手动运行时保留全部检查。
`test` 使用 cargo-nextest 和独立的 doctest 步骤。默认不重试，手动运行可选 `retry_failed` 对失败用例单独重试一次。

发版时只复用同一提交在 `main` 上最近一次推送的成功 CI，且要求上述五项检查全部成功（兼容旧检查名 `Check (macos-15)`）。查询失败、结果不完整或手动试编都会执行完整的发版前验证。
Linux 发行包使用 Ubuntu 24.04 构建，macOS Apple Silicon 发行包仍在 `macos-15` 上原生构建。手动试编仅上传构建产物，只有推送 `v*` 标签才发布 Release。

### 本地按需命令

```bash
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
for file in scripts/*.sh; do bash -n "$file"; done

# 端到端脚本（需先构建 debug 二进制）
cargo build --locked --bin prontera-server --bin prontera-bot
bash scripts/e2e.sh
```

## 🔐 安全与边界

- 请勿提交官方客户端资源、配置导出、本地配置、数据库、私钥或任何凭据。
- 运行数据与 `prontera.toml` 已被 `.gitignore` 排除。
- 仓库启用 Secret Scanning、Push Protection、Dependabot、Actions 40 位 SHA 固定及白名单策略，并通过 CI 执行 `cargo audit`。
- 安全漏洞请通过 [Private Vulnerability Reporting](https://github.com/Cnkore007/Prontera/security/advisories/new) 私下报告，详见 [SECURITY.md](SECURITY.md)。

## 📚 文档

| 文档 | 内容 |
| --- | --- |
| [PROJECT_STATUS.md](docs/PROJECT_STATUS.md) | 当前进度、验证结果与已知边界 |
| [CHANGELOG.md](CHANGELOG.md) | 版本发布记录 |
| [ROADMAP.md](ROADMAP.md) | 后续里程碑 |
| [architecture.md](docs/architecture.md) | 进程、线程、会话、持久化与安全边界 |
| [protocol.md](docs/protocol.md) | 协议与运行时细节 |
| [RO3EMU_PARITY_2026-12-22.md](docs/RO3EMU_PARITY_2026-12-22.md) | 与 ro3emu 的完整度对比 |
| [CONTENT_GAP.md](docs/CONTENT_GAP.md) | 内容缺口 |
| [SCRIPTED_GAPS.md](docs/SCRIPTED_GAPS.md) | 脚本副本剩余事项 |
| [SECURITY.md](SECURITY.md) | 安全报告与支持版本 |

## 📄 许可

本项目采用 [GPL-3.0-or-later](LICENSE) 或 [MIT + NO CLAUDE（MITNC-1.0）](LICENSE-MITNC) 双许可发布，可自行选择其中一种。MITNC-1.0 沿用 MIT 式许可，但明确排除 Anthropic, PBC 及相关实体，属于源码可用许可，不是 OSI 开源许可。已发布的 `v0.0.3` 及更早版本仍受其发布时的许可证约束。请勿提交或分发受版权保护的官方客户端资源、导出数据、本地配置、数据库文件或私钥。
