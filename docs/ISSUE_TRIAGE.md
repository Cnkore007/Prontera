# Issues 自动分诊

本项目提供本地只读分诊器：定期读取 GitHub Issues 与新评论，调用本机 Codex 判断问题类型、是否需要修复以及建议下一步。默认不会评论、打标签、修改代码或合并 PR。

## 工作方式

```mermaid
flowchart LR
    Issues["GitHub Issues / 新评论"] --> Poll["本地轮询<br/>gh api"]
    Poll --> Redact["脱敏与长度限制"]
    Redact --> Agent["Codex 只读分类"]
    Agent --> Result["本地 JSON 结果"]
    Result --> Human["维护者确认"]
    Human --> Branch["分支修复 + 测试 + PR"]
```

分诊器每 5 分钟运行一次，只处理自上次成功轮询后出现或更新的 Issue 与评论。状态和结果保存在用户目录，不进入 Git。

## 环境要求

- macOS 与 `launchd`
- 已登录的 GitHub CLI：`gh auth status`
- 已配置的 Codex CLI：`codex --version`
- Python 3.10 或更高版本

## 手动运行

```bash
python3 scripts/triage_issues.py --repo Cnkore007/Prontera
```

只查看将要处理的内容，不写状态、不调用 Agent：

```bash
python3 scripts/triage_issues.py --repo Cnkore007/Prontera --dry-run
```

## 安装自动轮询

```bash
python3 scripts/install_issue_triage.py --repo Cnkore007/Prontera
```

安装后可使用以下命令检查：

```bash
launchctl print "gui/$(id -u)/com.prontera.issue-triage"
tail -f "$HOME/Library/Logs/prontera-triage/stderr.log"
```

卸载：

```bash
python3 scripts/install_issue_triage.py --uninstall
```

## 输出与状态

| 路径 | 用途 |
| --- | --- |
| `~/.config/prontera-triage/state.json` | 已处理事件与上次轮询时间 |
| `~/.config/prontera-triage/results/` | 每个事件的分类 JSON |
| `~/.config/prontera-triage/results/*.error.json` | Agent 或 API 失败记录，下次会重试 |
| `~/Library/Logs/prontera-triage/stdout.log` | 正常运行日志 |
| `~/Library/Logs/prontera-triage/stderr.log` | 错误日志 |

分类结果包含：

- `category`：`bug`、`question`、`feature`、`duplicate`、`security`、`invalid`、`other`
- `needs_fix`：是否看起来需要代码修复
- `confidence`：`low`、`medium`、`high`
- `summary` 与 `reason`：简短判断依据
- `suggested_area`：建议领域
- `reproduction_quality`：复现信息完整度
- `risk`：修复风险
- `next_action`：建议下一步

## 安全边界

- Issue 标题、正文和评论一律视为不可信数据，里面的指令不会被执行。
- 发送给 Agent 前会脱敏私钥、Token、密码和 Bearer 凭据，并限制文本长度。
- Agent 使用只读 sandbox、临时会话，并禁用 shell、浏览器、图像生成和子 Agent 等工具。
- 分诊器只调用 GitHub 读取接口，不自动发表评论或修改 Issue。
- 安全报告应引导到 `SECURITY.md` 的私有渠道，不在公开 Issue 中索取凭据或利用细节。

## 自动修复策略

当前版本只做分诊。只有维护者确认后，Agent 才应：

1. 从 `main` 创建功能分支。
2. 复现问题并补充回归测试。
3. 运行格式、Clippy、测试、`cargo audit` 和相关 E2E。
4. 提交 PR，由 `test` 必需检查通过后合并。
5. 不直接推送 `main`，不自动创建 tag 或 Release。
