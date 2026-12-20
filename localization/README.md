# 本地化文件

本目录只存放**翻译覆盖层和元数据**，不提交客户端原始 `Localization_en.json`、任务脚本、NPC 配置或任何游戏素材。

## 目录格式

```text
localization/
  zh-CN/
    text.json       # {"文本ID":"译文"}
    meta.json       # 来源、许可证、客户端版本、审校状态
    glossary.json   # 术语表，仅参考，不参与运行时
```

`text.json` 的键与客户端 `Localization_en._iID` 完全一致。译文必须保留原文中的 `@{n}` 占位符；空字符串、未知 ID 和占位符不一致的条目会被拒绝并回退英文。

## 分类导入译文

审校后的 CSV 可以批量合并进覆盖层，再执行上面的导出命令：

```csv
id,category,source,translation
1001001,npc,审校者,药水
1001002,item,审校者,"剑，铁"
```

- `id`、`translation` 为必填列；`category`、`source` 为审计列，当前不改变自动分类统计。
- 分类建议使用 `npc`、`map`、`item`、`skill`、`task`、`buff`、`ui`。
- ID 必须存在于客户端文本表，译文不能为空，`@{n}` 占位符必须与英文完全一致。
- 重复 ID、未知 ID 或占位符错误会终止导入，且不写入部分结果。
- 可重复传入多个 `--import`，后文件覆盖前文件的同 ID 译文。

```bash
cargo run -p ro3-data --bin l10n -- \
  --base /path/to/client-export \
  --pack localization/zh-CN \
  --locale zh-CN \
  --import reviewed-npc.csv \
  --import reviewed-items.csv \
  --out /path/to/client-patch/config \
  --strict
```

## 术语表校验与审校报告

分类翻译审校可以在导入/导出时启用术语表校验。术语表使用 CSV，列为 `source,target,category,notes`（`category`、`notes` 可省略，仅作审计信息）：

```csv
source,target,category,notes
Potion,药水,item,示例术语
Red Potion,红色药水,item,示例术语
```

> 以上仅为工具演示用的少量原创示例术语，**不是完整游戏文本或官方译名**。仓库不复制 pandaws/rAthena 的译文；`zh-CN/glossary.json` 仍是仅参考、不参与校验的文件。

校验规则：

- 源文本包含已知术语时，译文必须包含对应术语译法（ASCII 术语按大小写不敏感、词边界匹配；中文按子串匹配）。
- 同一 `source` 在术语表中对应多个不同 `target` 时作为冲突错误报告，不猜测采用哪一条。
- 源文本不包含任何已知术语时，按 `--unknown-terms` 策略处理：`ignore` 忽略、`warn` 记为警告（默认）、`error` 记为错误。
- 同时校验译文非空与 `@{n}` 占位符集合一致；空译文或占位符不一致记为错误。
- 任何错误都会使命令返回非零退出码，且**不会写入或部分修改**语言包/导入结果；`--review-report` 报告本身会原子写出供审校查看。
- `--glossary` 启用后，校验范围是导入合并后的完整译文集合（未传 `--import` 时校验现有 `text.json`）。

```bash
cargo run -p ro3-data --bin l10n -- \
  --base /path/to/client-export \
  --pack localization/zh-CN \
  --locale zh-CN \
  --import reviewed-npc.csv \
  --glossary glossary.csv \
  --unknown-terms warn \
  --review-report review.json \
  --out /path/to/client-patch/config
```

审校报告 JSON 包含：

```json
{
  "terminology": {
    "checked": 100,
    "errors": 1,
    "warnings": 2,
    "issues": [
      {
        "id": 1001001,
        "kind": "missing_term",
        "severity": "error",
        "term": "Sword",
        "source": "Iron Sword",
        "translation": "铁刀",
        "detail": "source term 'Sword' must be translated as '剑'"
      }
    ]
  },
  "translation_memory": {
    "total": 2,
    "conflicts": [],
    "query": []
  }
}
```

`kind` 取值：`placeholder`、`missing_term`、`unknown_term`、`glossary_conflict`；`severity` 取值：`error`、`warning`。

## 翻译记忆（TM）

翻译记忆 CSV 使用 `source,translation,category,notes`（`target` 也可替代 `translation`，`category`、`notes` 可省略）。纯函数位于 `ro3_data::localization`：

- `TranslationMemory::parse_csv(&str)`：导入时校验空值、`@{n}` 占位符与表头，任何错误整份失败；精确重复项去重。
- `TranslationMemory::from_entries(Vec<_>)`：纯函数去重并按 `source,target,category,notes` 稳定排序。
- `TranslationMemory::query(source)`：精确查询，结果按同样顺序返回。
- `TranslationMemory::conflicts()`：提示同一 `source` 存在多个不同译文的条目。

命令行可通过 `--tm memory.csv` 加载并校验翻译记忆，`--tm-query SOURCE` 查询指定原文（需同时提供 `--tm`）；结果合并在 `--review-report` 的 `translation_memory` 字段中。

```csv
source,translation,category,notes
Sword,剑,item,示例记忆
Sword,剑,item,重复行会被去重
```

## 生成客户端文本表

```bash
cargo run -p ro3-data --bin l10n -- \
  --base /path/to/client-export \
  --pack localization/zh-CN \
  --locale zh-CN \
  --out /path/to/client-patch/config \
  --strict
```

输出：

- `Localization_en.json`：翻译覆盖 + 英文回退，供当前只识别英文表名的客户端使用。
- `report.json`：已翻译、缺失、未知 ID、空译文、占位符错误，以及 NPC/地图/道具/技能/任务/Buff/UI 分类覆盖率。

`--strict` 在覆盖率不足或存在校验错误时返回非零退出码，适合 CI。输出目录必须位于客户端导出目录之外，工具不会修改原始导出。

## 服务端展示文本

在 `prontera.toml` 中启用：

```toml
[localization]
locale = "zh-CN"
dir = "localization"
```

服务端只覆盖自己负责展示的字符串（当前主要是 NPC 名和日志）。物品、技能、任务、地图和 UI 文本由客户端根据 ID 解析，必须使用上面生成的客户端文本表。

英文 `Localization_en` 始终作为逻辑文本来源。例如周期技能规则仍读取英文描述，不会因为中文覆盖而失效。

## 当前输入状态

本机只读盘点未找到完整、可授权的 RO3 客户端文本导出：上游测试 fixture 仅含 10 条 Synthetic 文本，`localization/zh-CN/text.json` 仍为空。现有工具可以完成分类、导入、校验与审校，但不能在没有原文底表时生成全量任务、NPC、道具、技能或 UI 译文。

开始全量汉化前需要提供一份授权导出，至少包含：

```text
config/Localization_en.json
config/NPCConfig.json
config/ItemConfig.json
config/MapConfig.json
config/DungeonConfig.json
config/SkillConfig.json
config/TaskConfig.json
config/BuffConfig.json
```

同时应提供客户端版本、导出时间与导出清单；原始客户端数据继续保留在仓库外。若只需先翻译纯文本，也要明确当前无法完成分类覆盖与配置引用审计。

## 来源与许可

- pandaws、rAthena 等 RO1 项目仅用于术语表和文件格式参考。
- 不复制来源或许可不明确的译文；逐字复用前必须确认许可证并保留署名。
- 每个语言包必须在 `meta.json` 中记录客户端版本、来源、权利依据、译者和审校状态。
- 游戏原文的翻译授权由运营/法务确认；仓库只提供工具和可审计的覆盖层。
