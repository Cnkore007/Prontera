# 项目进度核对

更新时间：2026-12-28。当前 `main` 分支最新提交为 **`b567b42`**（PR #24，异常移动/网关滥用/HTTP 安全计数器扩展，已通过 `main` 6/6 CI Run `#52138597419`）；此前 PR #23（`67f1904`）完成 P2 可观测性与启动校验加固，PR #22（`a356ba9`）优化了 CI/发版流程，最新发布版本为 **`v0.0.5`**（`be171a9`，PR #21，含 P0 PR #19 与 P1 PR #20）。

当前工作分支 `fix/p0-p1-e2e-observability` 基于 `main @ b567b42`，正在排查并修复每周 E2E 邮件失败、补齐剩余反作弊候选指标与运维文档（尚未合并、待 CI 验证）。

运维、监控、备份恢复与发版操作见 [OPERATIONS.md](OPERATIONS.md)。

本文件是当前进度快照；各切片的历史实现细节、v0.0.2–v0.0.4 审计记录保留在下方历史章节以及 `PARITY_UPDATE_*.md`、`CONTENT_GAP.md` 与 `SCRIPTED_GAPS.md` 中。

与当前 ro3emu C# 服务端的逐系统对比见 [RO3EMU_PARITY_2026-12-22.md](RO3EMU_PARITY_2026-12-22.md)。

## v0.0.5 与 CI/发版最新进展（已合并至 `main`）

- **P0 架构止血（PR #19，`f492307`）**：
  - `crates/ro3-world/src/lib.rs` 拆分瘦身 96.2%（52,825 → 2,008 行），拆出 15 个高内聚子模块（`msg_id`、`session_lifecycle`、`world_dispatch`、`scene_aoi`、`world_tick`、`combat_runtime`、`buff_runtime`、`role_inventory`、`dungeon_runtime`、`dungeon_specials_runtime`、`role_progression`、`combat_helpers`、`inventory_helpers`、`tests`、`metrics`）。
  - `LoopState` 的 30 个内部字段收拢为 5 个子结构体（`WorldCoreStores`、`LifecycleState`、`WorldTimers`、`DungeonRuntimeState`、`SceneCombatState`），保持外部 API 兼容。
  - 新增虚拟时钟抽象 `ro3-world/src/clock.rs`（`Clock` trait、`SystemClock`、`ManualClock`），修复 `guild_challenge_tests.rs` 中全部 5 处墙钟抖动断言。
  - 清除服务端 crate（`ro3-world`、`ro3-data`、`ro3-db`、`ro3-http`、`ro3-micro`）中的 389 处生产 `.unwrap()` 与 150+ 处不安全 map 下标访问，生产 `.unwrap()` 归零。
- **P1 并发与性能优化（PR #20，`0eb2187`）**：
  - 在 `ro3-world/src/aoi.rs` 引入 `SpatialGrid` 空间网格索引（`GRID_CELL_SIZE = 68.0`）与 `BinaryHeap` `O(N log N)` 玩家上限重平衡，保留 60m/68m 迟滞、5m 替换阈值、强制远距单位及负/非有限坐标安全处理；`sync_all_aoi` 及进出场景同步改为按 `(scene, instance_id)` 批量刷新并共享零拷贝 `Bytes` 广播信封。
  - 新增 `AsyncCheckpointQueue`（`ro3-world/src/persistence.rs`），支持按角色保序合并快照、最大 64 并发在途写盘（`MAX_INFLIGHT_CHECKPOINTS = 64`）、无忙轮询空闲以及选角/离场/停机安全排空，消除 50ms 世界循环上的串行 fsync 阻塞。
  - 通过 `WorldMetricsSnapshot` 与 `/prontera/metrics` 导出 8 项慢 Tick 与异步持久化指标（`ticks_total`、`slow_ticks_total`、`max_tick_ms`、`checkpoint_async_submitted`、`checkpoint_async_coalesced`、`checkpoint_async_completed`、`checkpoint_async_failed`、`checkpoint_in_flight`）。
  - 新增 8 项单元测试覆盖空间网格等价性/安全性/高密度场景、异步持久化并发/合并/重试/排空及指标快照。
- **`v0.0.5` 发布（PR #21，`be171a9`）**：
  - 全部 12 个 `ro3-*` crate 版本从 `0.0.4` 升至 `0.0.5`；数据库 Schema 保持 **v70**（从 `v0.0.4` 升级无迁移成本；从 `v0.0.3` / v58 升级前仍需备份 `prontera.db`）。
  - 经 GitHub Actions 五路并行检查（`Lint & Audit`、`MSRV 1.89 Check`、`test`、`Check (macos-15)`、`Check (windows-latest)`）验证；`release.yml` 构建并发布 Linux `x86_64`、macOS `aarch64`、Windows `x86_64` 三端发行包。
- **CI 与发版优化（PR #22，`a356ba9`）**：
  - PR 仅修改仓库根目录或 `docs/` 下的 Markdown、`scripts/` 下的顶层 Shell 脚本时，跳过两个跨平台检查（推送 `main` 与手动运行仍执行全部检查）。
  - `test` 任务切换为 `cargo-nextest` 加独立 doctest 步骤，默认不重试，手动运行支持 `retry_failed` 对失败用例单独重试一次。
  - `release.yml` 仅复用同一提交在 `main` 上最近一次推送且五项检查全部成功的 CI 结果（查询失败、结果不完整或手动试编则执行完整发版前验证）；Linux 发行包使用 Ubuntu 24.04 构建。
- **P2 可观测性与启动校验加固（PR #23，`67f1904`，已合入 `main`）**：
  - 经 `main` 推送 CI **6/6 全部通过**（Run `#52124639605`：`paths`、`test`、`MSRV 1.89 Check`、`Lint & Audit`、`Check (macos-15)`、`Check (windows-latest)`）。
  - **反作弊行走拒绝细分、Tick 延迟直方图与限流慢 Tick 告警（`ro3-world`）**：
    - `crates/ro3-world/src/lib.rs`：重导出 `WalkRefusal`；新增 `SLOW_TICK_ALERT_STREAK = 5`、`SLOW_TICK_ALERT_COOLDOWN_TICKS = 60`、`TickDurationOutcome`；`WorldMetrics` / `WorldMetricsSnapshot`（保持 `Copy + Eq + Serialize`）增量添加 `walk_refused_log_only`、`walk_refused_nan`、`walk_refused_unwalkable`、`walk_refused_blocked`、`walk_refused_detour_too_long`、`walk_refused_too_fast`、`slow_tick_streak`、`slow_tick_max_streak`、`slow_tick_alerts_total`，并新增 `tick_duration_ms: ro3_metrics::FixedHistogram`、`tick_duration_snapshot()`、`record_walk_refusal(reason, enforced)`、`record_tick_duration_outcome(elapsed_ms, budget_ms)` 与 `WorldMetricsSnapshot::slow_tick_alert_active()`；保留 `record_tick_duration` 原签名与契约。
    - `crates/ro3-world/src/scene_aoi.rs`：接入 `record_walk_refusal`（区分强制拦截与 `WalkCheck::Log` 仅记录：`walk_refused` 计强制拦截，`walk_refused_log_only` 计 log-only，分原因计数器两者均计）。
    - `crates/ro3-world/src/session_lifecycle.rs`：改用 `record_tick_duration_outcome` 进行限流慢 Tick 日志输出（仅在阈值触发及冷却结束时 `warn!`，其余抑制为 `debug!`）。
    - `crates/ro3-world/src/metrics.rs`：扩展直方图断言，新增 `walk_refusal_counters_separate_enforced_and_log_only` 与 `slow_tick_streak_resets_and_alerts_respect_cooldown` 单元测试。
  - **启动配置校验加固与 `/prontera/metrics` 增量字段（`ro3-server`）**：
    - `crates/ro3-server/src/main.rs`：保留 `drain_timeout_seconds`（`1..=3600`）与 `tick_ms`（`1..=1000`）校验，新增 `server.public_host` 非空白、`server.data_dir` 非空、`http_port`/`micro_port`/`game_port` 非零且两两不重复、`cluster.utc_offset_seconds`（`-50_400..=50_400`）、`accounts.max_roles`（`1..=100`）、`accounts.login_attempts_per_minute`（`1..=10_000`）、`world.position_save_seconds`（`1..=3600`）、`world.reconnect_grace_seconds`（`0..=3600`，保留 `0` 禁用宽限期）；未知的 `world.walk_check` / `world.guild_founding` 回退值发出 `tracing::warn!`（不阻断启动）；新增不含 `operator_token` 的启动摘要日志 `log_startup_summary`。
    - `/prontera/metrics`（`metrics::build_snapshot`）严格增量扩展：`world` 下新增 9 个字段及 36 桶 `tick_duration_ms` 直方图，顶层新增 `alerts`（`slow_tick_streak`、`slow_tick_alert_active`、`slow_tick_alerts_total`、`checkpoint_failures_present`）。新增配置校验测试并更新 `snapshot_is_additive_and_uses_upstream_histogram_shape`。
  - **重连测试两处调度竞态修复（`ro3-world`）**：
    - CI run `51944381848` 的实际失败用例为 `reconnect_tests::incoming_close_during_gate_ban_validation_preserves_old_transport_and_auth`（而非 `gate_wrong_auth_and_world_refusals_share_limiter_across_nat`）。两处竞态均在 `crates/ro3-world/src/reconnect_tests.rs` 修复（未改动 `gate.rs`）：
      - `incoming_close_during_gate_ban_validation_preserves_old_transport_and_auth`：在 `read_pool = 1` 下先等待 `ticks_total != 0` 让首 tick `tick_market() -> refresh_stalls()` 完成，再占用唯一读连接，避免 200ms 超时；并将 `release_rx.recv().unwrap()` 改为 `let _ = release_rx.recv()` 以消除次生 unwind panic。
      - `reconnect_gate_wire_flow`：后续 `SwitchToAccount` RPC/请求与 `NewConnection` 请求改由 `wire.send(...)` 经 `serve_connection` 串行分发，与生产 `GameGate` 一致，消除在 `gate.rs` 设置 `account = Some(account)` 前绕过 TCP 直接调用 `replacement_handler.handle(...)` 的竞态。
- **异常移动与反作弊计数器扩展（PR #24，`b567b42`，已合入 `main`）**：
  - 经 `main` 推送 CI **6/6 全部通过**（Run `#52138597419`：`paths`、`test`、`MSRV 1.89 Check`、`Lint & Audit`、`Check (macos-15)`、`Check (windows-latest)`）。
  - **HTTP 安全与反滥用计数（`ro3-http`）**：`crates/ro3-http/src/lib.rs` 新增无锁 `HttpMetrics` / `HttpMetricsSnapshot`（`login_rate_limited`、`login_refused`、`gift_rate_limited_ip`、`gift_rate_limited_account`、`gift_auth_refused`、`gift_role_mismatch`、`gift_invalid_code`、`operator_denied`）及 `HttpState::metrics_counters` / `with_http_metrics(...)`（`HttpState::new` 签名不变），`operator_denied` 独立于 `.world` / `.inbound` / `.outbound`；新增 4 项单测。
  - **世界异常移动与网关滥用计数（`ro3-world`）**：`WorldMetrics` / `WorldMetricsSnapshot`（保持 `Copy + Eq + Serialize`）增量新增 8 项计数器：`walk_dropped_dead_or_frozen`（`scene_aoi.rs`）、`walk_dropped_carry_predated`（`scene_aoi.rs`）、`gate_unencrypted_connect_refused`（`gate.rs`）、`gate_invalid_sign_refused`（`gate.rs`）、`gate_switch_account_mismatch`（`gate.rs`）、`gate_reconnect_rate_limited`（`session_lifecycle.rs`）、`gate_reconnect_refused`（`session_lifecycle.rs`，含 `gate_reconnect_rate_limited` 的超集）、`gate_ip_conn_limited`（`gate.rs`）。`gate.rs` 仅做 `AtomicU64::fetch_add` 计数，未改动锁与调度顺序；`metrics.rs` 新增 `abnormal_movement_and_gate_abuse_counters_snapshot` 单测。
  - **`/prontera/metrics` 导出与 E2E 校验（`ro3-server`、`scripts/e2e-metrics.sh`）**：`crates/ro3-server/src/main.rs` 共享 `Arc<ro3_http::HttpMetrics>` 并严格增量导出 8 项新 `world` 字段、顶层 `http` 对象及顶层 `anticheat` 汇总（`abnormal_movement_total`、`gate_abuse_total`、`http_abuse_total`、`walk_refused_total`、`walk_refused_log_only`；`gate_abuse_total` 排除 `gate_reconnect_rate_limited` 子集，避免双重计数），保留全部既有键并更新 `snapshot_is_additive_and_uses_upstream_histogram_shape`。`scripts/e2e-metrics.sh`（兼容 Bash 3.2）修复第 5 步 `(.world == $prev.world)` 受 50ms tick 推进影响的既有误报（排除 tick 演进字段后比对稳定字段，并校验 `ticks_total` 不减、6 次未授权探测令 `operator_denied` 与 `http_abuse_total` 各 `+6`），并在第 2/4 步校验 `http` / `anticheat` 字段与代数恒等式。
  - **PR #24 留存候选**：`combat_runtime.rs:377`（技能冷却未到拒绝）、`scripted_rides.rs:316,843`（骑乘/朝向 `.is_finite()` 检查）、`war_vehicles.rs:1534`（超距错误 804）。
- **P0/P1 E2E 修复、反作弊候选指标与运维文档（`fix/p0-p1-e2e-observability`，进行中，待静态复核与 CI 验证，尚未合入 `main`）**：
  - **注**：本机未执行 `cargo` 编译或测试；以下改动待独立静态复核并通过 CI 验证后方可计为已验证。
  - **3 项反作弊候选指标（`ro3-world`）**：`WorldMetrics` / `WorldMetricsSnapshot`（保持 `Copy + Eq + Serialize`）增量新增 `skill_cast_cooldown_refused`（`combat_runtime.rs:372-386`，普攻/技能 `3012` 冷却拒绝）、`ride_invalid_face_refused`（`scripted_rides.rs:842-860`，驾驶位有效骑乘非有限或越界朝向拒绝；跳过内部纯函数 `scripted_rides.rs:316` `reached_along`）与 `vehicle_out_of_range_refused`（`war_vehicles.rs:513-521`，生产 `npc_interact_vehicle` 返回 `ERROR_NPC_TOO_FAR` `804`；`#40` 所指 `1549` 实为单测）；`metrics.rs:321-336` 新增 `action_and_ride_refusal_counters_snapshot` 单测。
  - **`/prontera/metrics` 与 `e2e-metrics.sh` 同步（`ro3-server`、`scripts/e2e-metrics.sh`）**：`crates/ro3-server/src/main.rs` 增量导出上述 3 项 `world.*` 字段，保留 `walk_refused_total` / `walk_refused_log_only` / `gate_abuse_total` / `http_abuse_total` 不变，新增 `anticheat.action_abuse_total = skill_cast_cooldown_refused + vehicle_out_of_range_refused`，并将 `anticheat.abnormal_movement_total` 更新为纳入 `ride_invalid_face_refused`；同步更新 `snapshot_is_additive_and_uses_upstream_histogram_shape` 及 `scripts/e2e-metrics.sh`（Bash 3.2 兼容）第 4/5 步键与恒等式校验。
  - **每周 E2E 邮件校验加固（`scripts/e2e-mail.sh`，Run `#52183249625`）**：日志定位到 `e2e-mail.sh:99` 的裸 `assert`（`item` 堆叠汇总校验）；只读 Rust 审计确认 `save_mail_claim` 在回复 `ClaimMailRsp { result: 0 }` 前已同步提交（未发现 Rust bug）。由于原裸 `assert` 未打印 `item_sum` 且单写者本地复现未触发 `-wal` 解链，确切瞬时值仍存在诚实的不确定性；而脚本在服务端运行期间打开可写 Python `sqlite3` 连接（原 `L68`/`L97`/`L157`）为最明确隐患。已替换为可移植 `awk`、全 `mode=ro` + `finally: close()` 连接、在校验 claim 数据库前先执行 `stop_server`（排空并 `db.flush()`）、补齐两处 `mailbox` 查询的 `WHERE role_id = ?` 限定，并加入打印关键行状态的诊断断言。
  - **运维手册**：新增脱敏 [OPERATIONS.md](OPERATIONS.md)，覆盖启动配置校验与脱敏摘要清单、`/prontera/metrics` 监控指南、SQLite WAL 在线/冷备恢复（Schema v70）与 `v*` 发版清单（Ubuntu 24.04 glibc 2.39、校验和、复用 5 项 `main` CI）。
  - **CI 稳定性与 Node 24 升级（`.github/workflows/{ci,e2e,release}.yml`）**：
    - `actions/checkout` 升至 `v7.0.1`（`3d3c42e5aac5ba805825da76410c181273ba90b1`），`actions/cache` 升至 `v6.1.0`（`55cc8345863c7cc4c66a329aec7e433d2d1c52a9`），消除 CI 运行的 Node.js 20 弃用警告（`release.yml` 中 `upload-artifact` / `download-artifact` 暂未改动）。
    - 将 `ci.yml` 的 macOS 编译检查拆为独立任务 `Check (macos)` 并迁至独立硬件池 `macos-15-intel`（使用隔离缓存键，工作区无 `target_arch` 条件编译；`release.yml` 仍保留 `macos-15` 原生构建 `macos-aarch64`），规避 GitHub Apple Silicon ARM64 托管池 15 分钟排队超时；`paths` 拆分为 `skip_windows` 与更精细的 `skip_macos`（PR 仅涉及非 macOS 相关路径且 diff 不含 `target_os`/`macos`/`darwin`/`std::os::`/`extern "C"`/`libc` 时跳过，`main` 推送与手动运行仍全量执行）；`release.yml` CI 复用校验同步兼容 `Check (macos)` 与旧名 `Check (macos-15)`。
  - **只读审计留存后续项（未修改对应文件）**：运行中打开可写 SQLite 的其他 E2E 脚本（`scripts/e2e-private-chat.sh:92,107,117,135`、`scripts/e2e-dungeons.sh:163`、`scripts/e2e-guild.sh:109`、`scripts/e2e-shop.sh:101`）、GNU `sed -i -e`（`scripts/e2e-shutdown.sh:80`），以及 `release.yml` 中 `actions/upload-artifact` / `actions/download-artifact` Node 24 升级。

## 结论

- `v0.0.5`（含 P0 PR #19、P1 PR #20）、PR #22 CI/发版优化、PR #23（`67f1904`，P2 可观测性与启动校验加固）与 PR #24（`b567b42`，异常移动/网关滥用/HTTP 安全计数器，6/6 CI 通过）已合并到 `main`；历史上的 v0.0.3 发布整理与 Issue #9 修复同样保留在主干与下方审计记录中。
- 当前数据库 Schema 为 **v70**，工作区包含 12 个 crate，输出 `prontera-server` 与 `prontera-bot`。
- 基础服务端链路、生活职业、Rift 权威运行时、Mock Battle 战场、Survivor 核心流程、Guild Challenge/Whale/Melody 子集和 Boss 轮转均有自动化测试覆盖。
- 脚本化 guides 路线已接入，`1000401 Maya's nest` 进入目录并通过实际准入测试。
- 脚本化 cannon 已接入，`1000501 Airship` 进入目录；登炮、离炮、开火、飞船巡航、远程 AOI 与 10003 击杀进度均有自动化覆盖。
- 脚本化 ride/drive 已接入，`1000301 Bobo and the Deniro` 进入目录；alone 路线、座位/3C/carry、驾驶区域采样、下车延迟与 `continuesTo=1000401` 均有自动化覆盖。
- 脚本化 companions 已接入，`1022001 Payon Forest` 的友方 NPC 具备独立 AI、玩家优先索敌、击杀信用、Boss 范围命中与死亡不复活；真实客户端表现仍未验证。
- Melody 30% Opening Movement 已接入：52 秒阶段、三轮红蓝音符、同色触碰移除、异色击退、剩余音符 30% 最大生命爆炸，以及场景/镜头/BGM 恢复、重连补发和 Boss 隐藏后重建。
- Melody P2–P3 战斗内容已接入：普通轮转声刃、70% 水墙与 48.3% 漩涡、15% `6008100` 末段 Harp、Shadow/Almagia 生成与离场；弹体在 Almagia 离场后继续飞行，脚本单位不参与通关清怪或击杀奖励。inferred 几何与真实客户端表现仍未验证。
- ChaosCourt 已接入三阶段权威脚本：70%/40% 血量地板、跨阈值跳阶段、Almagia/雕像、EffectData 预警时长与几何、按场种子随机选择、红蓝音符、Kun、灯光、音乐盒水柱、冲击波和脚本单位清理；上游 inferred 规则与真实客户端表现仍未验证。
- Ilmata 剧情与拍卖已接入：3005/3006/3007 按成员发送并以剧情完成/60 秒超时门禁结果；Whale 大厅迁入作者落点，Kafra 确认后由客户端 30400 逐人进入下一阶段。v61 支持活动 125 拍卖发布、手动/固定价/代理竞价、预购与暂停恢复、批量操作、世界拍卖转移、dungeon 放弃/流拍分配、分红、个人历史和一次性绑定邮件发货。玩家上架是上游明确不注册的客户端契约，不是待补缺口；真实客户端与 inferred 规则仍未验证。
- 普通副本与公会联赛拍卖生产链已接入：个人奖励与资格同事务、run ready/finalize 恢复、人数档与胜负档、持久参赛者/比赛日程、当前成员复核、未达标模板 1124 邮件及 schema v62 自愈。联赛当前为简化击杀积分，完整战斗赛制仍未移植。
- raid trial 全目录已接入：16 个脚本、50 个 trial、12 种规则，包含占位、击杀、携带、牵引、连线、移动扫掠、旋转激光、引信、波次、冲锋与组合回放；重复调度、Boss 阶段、buff、AOI 与实例清理均有回归。
- Tower/Valhalla/Realm/Training 已接入：楼层与宠物编队战斗、属性压制、首通奖励、Valhalla 挑战/祈祷、Realm 准备/共享复活/荣誉、Training 倒数/DPS/奖励；Schema v63 保存权威宠物名册，v64 保存 Training 结果并接入任务 210006。真实客户端表现仍未验证。
- Tower/Valhalla 任务目标已接入：101007/101010 参与与胜利计数、101014/104008 最高楼层、334001 指定 Valhalla 层；任务进度与副本奖励同事务提交，并在登录和接取任务时补算历史通关状态。
- 经济与角色社交切片已接入：礼物码、玩家市场、摊位、普通拍卖生产端、语音消息、酒馆与冒险团形成服务端闭环；Schema v65–v70 保存市场、外观/职业专精、通用宠物/图腾/Emblem/Paragon 和社交状态，冒险团仪式/召集/奖励与重开恢复有专项回归。
- Mock Battle 战场子集已接入：40v40 整队平衡、准备/主战场/死亡决战、PvP/PvE 与助攻/Boss 血量计分、刷怪/物资、虚拟队伍、Madogear 座位/驾驶/技能/伤害/摧毁、30117/30132、原子结算与登录重放；官方客户端表现未验证。
- Survivor 核心服务端闭环已接入：100 人/5 队、整队匹配、职业/选点、毒圈、物资与升级、死亡/掉落/免费复活/ID 卡/队友复活/放弃、排名/积分/段位、货币奖励、5003 同步、原子义务与登录重放；商店、Magic Dice/Adventure、完整 follow、观战和周任务仍待补。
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
| Mock Battle / Leisure Forty | 40v40 战场、PvP/PvE 计分、虚拟队伍、Madogear、原子奖励与恢复已实现当前子集 | 官方客户端回放、载具/技能/经济边界和上游 inferred 规则待校准 |
| Survivor / Chicken | 核心匹配、职业/选点、毒圈、物资、复活、排名、积分与奖励已实现当前子集 | 商店、Magic Dice/Adventure、完整 follow、观战、周任务与官方客户端验证仍缺失 |
| Ilmata / Guild Challenge | 管理、单/多场景战斗、Whale 迁移/鲸背、Melody 90%/30%/P2–P3、ChaosCourt、剧情/Kafra/大厅、活动/普通副本/联赛拍卖闭环已实现 | 联赛完整赛制、Event/GM 发布边界、通用邮件精确装备快照仍待补；玩家上架为上游明确禁止的客户端契约；真实客户端兼容未验证 |
| 经济与角色社交 | 礼物码、市场、摊位、普通拍卖、语音、酒馆、冒险团及通用角色成长已实现当前子集 | 宠物跟随/战斗、图腾技能效果、Emblem 完整养成、坐骑属性与部分职业专精目标仍待补；真实客户端未验证 |
| Boss 技能 | 普通轮转、show 时间轴、增益、召唤、地面物、预警、环带与位移子集已实现 | 仍使用 `HitEffect` 回退，完整 EffectData 表现未移植 |
| 技能净化 | Cleanse/Cleanse2、Antidote 与 Detoxify 已接入锁定、范围与治疗命中路径 | 覆盖指定类别及 +50/+79 副本、可驱散限制与 Detoxify 持续毒免疫；真实客户端表现未验证 |
| 脚本化副本 | 12 个重建场景全部进入目录；guides、cannon、飞船巡航、远程 AOI、ride/drive、companions、续关与 16/50 raid trial 已实现 | 真实客户端 companion 战斗、raid 预警/移动/命中与 ride 手感未验证 |
| 特殊副本 | Tower 楼层/宠物/首通、Valhalla 挑战/祈祷、Realm 准备/复活/荣誉、Training 倒数/DPS/奖励与 Tower/Valhalla 任务目标已实现 | 官方客户端完整流程未验证；Tower 其他玩法宠物与全客户端表现不在本切片内 |
| 本地化与客户端数据 | 脚手架、校验和只读审计已完成 | 仓库不包含官方素材、导出数据、密钥或运行数据库 |

更细的待办见 [CONTENT_GAP.md](CONTENT_GAP.md) 与 [SCRIPTED_GAPS.md](SCRIPTED_GAPS.md)。

## v0.0.3 发布验证

| 检查 | 结果 |
| --- | --- |
| `cargo test --workspace --locked -- --test-threads=1` | 1183 passed，0 failed |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过，零警告 |
| `cargo fmt --all -- --check` | 通过 |
| `cargo audit` | 通过；5 条既有警告（chrono 未维护与 4 个 yanked 依赖） |
| `for file in scripts/*.sh; do bash -n "$file"; done` | 通过 |
| Markdown 本地链接与 `git diff --check` | 通过 |
| `bash scripts/e2e.sh` | 通过，25 条 kill receipts；包含重启与崩溃恢复 |
| `bash scripts/e2e-party.sh` | 通过，覆盖队伍标记同步与重连恢复 |
| `bash scripts/e2e-guild.sh` | 通过，覆盖公会创建与扣费 |
| `bash scripts/e2e-dungeons.sh` | 通过；私人副本、多人 Boss、共享实例与返回路径 |
| `RUST_MIN_STACK=16777216 cargo test --workspace --locked -- --test-threads=1` | 1183 passed，0 failed；两条拍卖生产链与重连回归通过 |

测试主要使用合成配置与加密协议机器人；真实客户端的完整显示和玩法兼容性仍需单独验证。

## 本轮验证

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 通过，零警告 |
| `cargo test --workspace --locked -- --test-threads=1` | 1177 passed，0 failed |
| `cargo audit` | 通过；保留 5 条既有警告（1 条 unmaintained、4 条 yanked） |
| `for file in scripts/*.sh; do bash -n "$file"; done` | 通过 |
| `cargo build --locked --bin prontera-server --bin prontera-bot` | 通过 |
| `bash scripts/e2e.sh` | 通过，25 条 kill receipts；包含重启与崩溃恢复 |
| `bash scripts/e2e-dungeons.sh` | 通过；私人副本、多人 Boss、共享实例与返回路径 |
| `bash scripts/e2e-party.sh` | 通过；队伍标记、聊天、Buff 与重连恢复 |
| `bash scripts/e2e-guild.sh` | 通过；公会生命周期、邮件与之家 |
| `git diff --check` | 通过 |

## 本轮 raid 与特殊副本验证（2026-12-26）

- 该切片完成时：`cargo fmt --all -- --check`、严格 Clippy、服务端/机器人构建、1,229 个串行 workspace 测试、四条加密 E2E、全部 Shell 语法检查与 `git diff --check` 均通过；主 E2E 核验 25 条 kill receipts。
- Raid 专项覆盖 28 个用例：全目录解析、12 种规则、波次逐次生成/清理、激光预警启动与单次扫掠、引信提前/延后判定、冲锋冻结目标/导航截止、携带 buff 消费、Boss 范围破坏、组合回放与中断清理。
- 特殊副本专项覆盖 15 个集成用例与 6 个纯函数用例：Tower 宠物编队/顺位补位/40% 支援/护盾吸收/清理、Valhalla 超时、Realm 队长与共享复活、Training 权威倒数、结果持久化/任务计数、重置、离场/并发结算与假人更新准入，以及 DPS/祈祷/动态难度和 Tower/Valhalla 结算与历史补算。
- Schema v63 的宠物名册测试覆盖降级到 v62、重开、stale revision 与损坏数据；Schema v64 增加 Training 权威结果 BLOB；未修改 protobuf 字段。
- 本轮仍只验证服务端与合成/加密协议路径；官方客户端表现和上游 **(inferred)** 规则不属于已验证结论。

## 经济与角色社交收尾验证（2026-12-26）

- 奖励实例化复用上游 `CharacterService.Awards`/`EquipmentAffixes` 的配置、背包页、堆叠与按实例生成规则；图腾/Emblem 不堆叠，装备缺配置失败关闭，背包满转邮件并保留快照。
- 修复成长、酒馆和冒险团发奖使用旧货币快照覆盖新余额的问题；关系 revision CAS、奖励、邮件和经济 receipt 在同一事务提交。
- 修复首次登录宠物/方案规范化重复递增 revision 的告警；角色上线只按加载到的 revision 提交一次规范化。
- `cargo fmt --all -- --check`、严格 Clippy、`cargo build -p ro3-server -p ro3-bot --offline`、1,269 个串行 workspace 测试、四条加密 E2E、Shell 语法检查与 `git diff --check` 通过；主 E2E 核验 25 条 kill receipts。
- 当前仍缺 Mock Battle 上游完整对齐、Survivor 商店/遭遇/观战/周任务、公会与领土后续，以及宠物跟随/战斗、图腾技能效果、Emblem 完整养成、坐骑属性、部分职业专精目标和普通拍卖专项客户端验证；未宣称经济与角色社交全部完成。

Melody 战斗与剧情切片没有修改数据库 Schema 或 protobuf 字段；拍卖闭环将 Schema 升级为 v61。新增测试使用合成配置，仍未进行官方客户端实测。

普通副本与联赛拍卖增量将 Schema 升级为 v62，未修改 protobuf 字段。

## Mock Battle 与 Survivor 进度整理（2026-12-26）

- Mock Battle 从可用性壳扩展为当前服务端战场子集：40v40 整队平衡、准备/主战场/死亡决战、PvP/PvE、助攻、Boss 血量、刷怪/物资、虚拟队伍、MMR/最近 20 场/统计、30117/30132 和原子恢复。Madogear 使用动态座位与配置入口，不再硬编码 seat 0，覆盖上车/换座/朝向/驾驶/技能/Buff/伤害/摧毁/清理。
- Survivor 核心流程已接入：entry 2、场景 2240101、100 人/5 队配置、整队队列/人数通知/ready、选职业/选点、毒圈、物资箱、拾取/丢弃/装栏/使用/升级、死亡掉落、免费复活、ID 卡、队友复活、放弃、排名、82633、积分/段位和货币 7 奖励。
- 结算使用 typed `TimedBattleState` 的 Chicken 字段，与 Mock Battle 共用原子义务路径；`DbChickenInfo` 通过 5003 同步。空 costs、货币成本、负积分、重复结算和重开恢复均有回归；未升级 Schema。
- 明确保留：Survivor 商店、Magic Dice/Adventure、完整 follow、观战、周任务；Mock Battle 上游完整规则与真实客户端表现。不要把本切片写成两个玩法全部完成。

最终验证：`cargo fmt --all -- --check`、严格 Clippy、`cargo build --locked --offline --bin prontera-server --bin prontera-bot` 与 `RUST_MIN_STACK=16777216 cargo test --workspace --locked --offline -- --test-threads=1` 通过，共 1,410 个测试（ro3-world 938、ro3-db 148、ro3-micro 59、ro3-data 91、ro3-bot 12、ro3-http 5、ro3-metrics 8、ro3-net 10、ro3-crypto 4、ro3-private-files 4、ro3-server 7）；`git diff --check` 通过。数据库保持 Schema v70。

## Melody 剧情与拍卖闭环（2026-12-25）

2026-12-26 上游复核（`0e45b365` / `v1.0.42`）发现活动 125 拍卖缺少普通副本与公会联赛生产者；Event 只有上游 trusted boundary、GM aid 而没有玩法生产者，通用邮件精确装备快照也未实现。活动 125 拍卖功能门禁、AUTO 上限幂等、查询/历史/COUNT/Get/PreStack、dungeon 邮件、全员放弃、World 转移和邮件退款已补齐；本轮继续接入普通副本与联赛拍卖生产链。这些结果不等于真实客户端验证，也不等于上游经济信封/会话所有权语义已对齐。

本轮最终验证：`cargo fmt --all -- --check`、严格 Clippy、`cargo check --workspace --all-targets --locked`、服务端/机器人构建、1,187 个 workspace 测试和 `git diff --check` 全部通过。主、队伍、公会、副本四条加密 E2E 全部通过，主 E2E 核验 25 条 kill receipts。验证结果只覆盖当前改动，不覆盖上段列出的剩余生产链。

普通副本与联赛拍卖补充验证：资格/个人奖励回滚、重复结算、空 finalize、实例 ID 与联赛 Outbox/1124 邮件重开、v62 自愈和两条世界发布路径均有专项回归。断线成员仍以当前在线实例成员为结算集合；完整联赛占点/夺旗/助攻/士气、Event/GM 发布边界和通用邮件精确装备快照仍未完成。

本轮最终验证：格式检查、严格 Clippy、服务端/机器人构建、1,183 个串行 workspace 测试与 `git diff --check` 通过；主、队伍、公会、副本四条加密 E2E 通过，主 E2E 核验 25 条 kill receipts。默认并行测试会触发既有重连测试的线程栈上限，因此全量测试使用 16 MiB 测试线程栈并串行执行。

- 最终验证：1,183 个 workspace 测试通过，严格 Clippy 零警告，格式检查、工作区检查与构建通过；主、队伍、公会、副本四条加密 E2E 全部通过，主 E2E 核验 25 条 kill receipts。拍卖专项覆盖 World 外部买家与参与者分红、dungeon 全员放弃随机分配、固定价自购断拍差价、代理退款、预购取消与绑定邮件重复领取保护。
- 剧情、大厅和活动拍卖在既有冻结结算边界上接入；普通副本/联赛拍卖增量将 Schema 升级为 v62，未修改 protobuf 字段。
- 新增开场/通关剧情门禁、超时放行、Whale 大厅去重、Kafra 后客户端逐人进入下一阶段、按冻结 attempt 身份发布且重复结算幂等、竞价 CAS、固定价/到期一次性发货、在线物品同步与重开迁移回归。
- 自动代理竞价、预购/暂停恢复、批量操作、世界拍卖转移、dungeon 放弃与流拍随机分配、持久邮件和完整个人历史已补齐；旧冻结日志缺少奖励变体身份时不会反复尝试无效恢复。
- 本切片自动化验证结果见下方“本轮验证”更新；合成配置与协议测试不等于官方客户端兼容认证。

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
- Melody P2–P3 新增声刃五种几何、type-10 弹体移动/扫掠命中/每轮一次、水墙提前 Lope 与离场续飞、漩涡五脉冲与腾空回避、末段 Harp 行、Almagia 离场时间重试去重、Shadow 去重与通关/奖励隔离、阈值只触发一次和缺数据失败关闭回归测试。
- ChaosCourt 新增场景单位、70%/40% 地板、跳阶段、最终阶段演出、预警数据、音符颜色伤害/触碰破坏/剩余爆炸、脚本单位伤害隔离与清理回归测试。
- 技能净化按上游 `SkillCleanse` 规则接入：锁定、范围和治疗命中均移除匹配的负面 Buff，保留不可驱散控制与无关类别；Detoxify 清除不可驱散的毒类副本，并在 Buff 存续期间拒绝外部毒伤害。
- 首章任务补齐根任务退役前置、type 18 自动接受、装备品质目标、提交材料原子扣除与严格后代职业转职判定；场景 `m_kTaskPoints` 并入地图点集和任务 NPC 距离校验。
- 对导出中缺失几何的主线客户端剧情对话使用严格身份回退；审计区分客户端/服务器动作，UI 追踪动作与追踪点缺失仅保留告警，不再误判服务端不支持。

## 上一轮清理

- 删除未使用的 IPv6 占位函数、市场/护送/战争机器旧适配器及无用常量。
- 将仅供测试使用的 caravan、war machine 和 campfire protobuf 辅助函数标记为 `#[cfg(test)]`，不再进入生产编译。
- 移除模块级和函数级失效的 `dead_code` 抑制；清理后严格 Clippy 保持零警告。
- 修正 README、路线图和 parity 文档中的 Schema 版本、失效链接、过期任务描述与断裂项目符号。

ride/drive 与首章任务增量没有修改数据库 Schema 或 protobuf 字段；后续 Melody P2–P3 也未修改，剧情/活动拍卖切片将 Schema 升级为 v61，普通副本/联赛拍卖切片升级为 v62，Tower 宠物名册切片升级为 v63，Training 权威结果切片升级为 v64；当前经济/外观/成长/社交切片升级到 v70。

2026-12-22 按上游 113 个领域 Service 根等权统计的历史快照为 20 个主路径覆盖、53 个部分覆盖、40 个缺失，粗粒度覆盖率约 41.2%。本轮新增 Mock Battle、Survivor、经济与角色社交实现后尚未重算该指标；它只表示历史功能清单广度，不代表当前完成率、代码质量或客户端兼容率。

## 后续优先

1. 补齐首章真实客户端追踪点与任务材料来源，完成真机 walkthrough。
2. 补 Rift 三客户端加密 Boss/奖励 E2E，验证多人 readiness、私有房间、结算与重启补发。
3. 对 Mock Battle 当前战场子集做官方客户端回放，并继续校准载具、技能、计分与经济边界。
4. 对 Guild Challenge 拍卖闭环进行真实客户端验证；玩家上架保持关闭，与上游未注册客户端上架路由的契约一致。
5. 对已完成的 raid trial 全目录与 Tower/Valhalla/Realm/Training 做官方客户端回放，优先验证预警、移动、命中与结算表现。
6. 补齐 Survivor 商店、Magic Dice/Adventure、完整 follow、观战与周任务；继续补宠物跟随/战斗、图腾技能效果、Emblem 完整养成、坐骑属性与职业专精目标，再处理公会与领土。

## 结构债

- P0 重构已完成（PR #19，`f492307`）：`crates/ro3-world/src/lib.rs` 已从 52,825 行拆解至 2,008 行（拆出 15 个高内聚子模块，含独立 `tests.rs` / `metrics.rs`），`LoopState` 内部字段收拢为 5 个子结构体（`WorldCoreStores`、`LifecycleState`、`WorldTimers`、`DungeonRuntimeState`、`SceneCombatState`），引入 `clock::Clock` 抽象（`SystemClock` / `ManualClock`）并消除时间抖动单测，服务端生产代码 `.unwrap()` 全面清零。
- P1 性能与并发改造已完成（PR #20，`0eb2187`）：`SpatialGrid` 空间网格 AOI（68m 单元桶、`BinaryHeap` `O(N log N)` 重平衡、零拷贝 `Bytes` 广播）与 `AsyncCheckpointQueue` 非阻塞按角色保序异步持久化管线（最大 64 并发）已随 `v0.0.5` 发布。
- 剩余结构债：`crates/ro3-bot/src/main.rs` 仍约 1.1 万行，以及 `LoopState` 仍被兄弟模块直接访问的字段，待后续按需继续拆分与归组。
