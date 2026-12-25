# 会话管理器（Session Manager）方案

> 日期：2026-12-20。状态：设计稿，未开工。
> 目标：把「文件目录 + 一个 40 条的列表」变成一套完整、可运维的会话管理器 ——
> 能找到、能看清、能操作、能恢复、能清理，并且 TUI / CLI / 桌面端 / ACP 共用同一套实现。

## 1. 为什么要重做

现状（2026-12-20 实测，本机）：

| 事实 | 数字 |
|---|---|
| `~/.tango/sessions/*.jsonl` | 2536 个文件，507 MB |
| `tango --sessions` 能列出的 | 2317 条（去掉 218 个带 `parent` 的子会话和 1 个无内容文件） |
| 每次 `--sessions` 的代价 | 全量 `read_dir` + **逐个文件逐行 JSON 解析**，约 0.6s |
| `/resume` 选择窗能看到的 | **最近 40 条**（`serve.rs` 的 `sessions` 命令 `take(40)`），更老的只能靠 id 或 `/find` |
| `/find` 的代价 | 打开**每一个**会话文件，逐条消息扫（实测 CPython 解析全量约 2.2s，Rust 更快但同量级），无进度、不可取消、无缓存 |

也就是说：数据全在，但**没有索引、没有分页、没有按项目/模型/时间/状态的维度、没有批量操作、没有删除/归档/回收站、没有修复**。
「session 很多」不是数据问题，是缺少一个管理器。

数据源已经够用，不需要改协议格式：

- `meta` 行：`id` `createdAt` `cwd` `branch` `name` `alias` `parent` `forkOf` `model`；
- `message` 行：含 `usage`（输入/输出/缓存 token）+ `model`，因此**每会话的花费与 token 本来就能算**（`usage` 命令已在算，但只扫前 500 个会话、每次重算）；
- 其他事件：`compaction`（摘要/主题）、`rewind`、`elide`、`omit_images`、`model`（换模型）、`judge`/`flow`（自动档位）、`task_run`、`checkpoint`、`mail`/`handoff`、`gear`、`discuss`；
- 旁路状态：`~/.tango/locks/sessions/<id>.json`（谁在跑）、`~/.tango/goal/<id>.json`（autopilot）、`~/.tango/snapshots/`（git 快照）、`~/.tango/handoffs/`（队列）、`tasks.json`/`task-runs.json`（定时任务）、`cwds.json`（用过的目录）。

## 2. 现有能力盘点（不要重造）

| 已有 | 位置 | 缺什么 |
|---|---|---|
| 列表 + 排序（createdAt 倒序） | `SessionStore::list`（`session.rs:852`） | 只有 createdAt；没有增量、没有 lastActive、没有 token/花费 |
| 选择并切换 | `/resume`（=`/sessions`），picker `PickerKind::Session` | 只有 40 条、无分页、无详情、无批量 |
| 重命名 / alias | `session_rename` / `session_alias`，picker `ctrl+r` | 无标签、无收藏/置顶 |
| 预览（最近 20 条，截 200 字） | `session_preview`，picker `space` | 不能滚动/搜索/看花费和快照 |
| 全文搜索 | `/find`（`serve_sessions.rs:267`） | 全量扫、无进度、不可取消、无结果缓存 |
| fork 树 | `/tree` | 只画 `forkOf`，不能操作 |
| 导出 md/html | `/export` | 不能导出 JSONL/bundle，不能导入 |
| 成本报告 | `usage` / insights HTML | 只取前 500，每次全量重算，不在列表里显示 |
| 空会话清扫 | `sweep_empty`（10 分钟阈值，需无活进程） | 没有「看得到、可确认、可撤销」的清理界面 |
| 运行态 | `live_session_locks()` | 只看得到「活」，看不到模型/turn 状态/是否在等确认 |

结论：**新的只有三块** —— ① 索引与查询层；② 操作层（标签/归档/回收站/批量/导入导出/修复）；③ 一个真正的管理面板把这些串起来。

## 3. 功能清单

优先级：**P0 = 第一版必须**，P1 = 完整版，P2 = 更进一步。

### A. 找到（索引与查询）

| # | 功能 | 说明 | 优先级 |
|---|---|---|---|
| A1 | 会话索引 | `~/.tango/sessions/index.json`：每会话一行摘要（见 §6），读列表不再解析正文 | P0 |
| A2 | 增量刷新 | 以 `mtime+size+ino` 判断变化，只重读变了的文件；2500 个 stat ≈ 10ms | P0 |
| A3 | 分页 / 虚拟滚动 | 列表一次取一页（200 条），`↓` 到底自动续；取消 40 条上限 | P0 |
| A4 | 元数据搜索（瞬时） | 模糊匹配 name/alias/topic/cwd/branch/model/tags | P0 |
| A5 | 过滤维度 | 项目(cwd) · 分支 · 模型 · 类型（chat / 子代理 / 定时任务 / /bg） · 状态（运行中 / 空闲 / 已关闭 / 归档 / 回收站） · 时间（今天 / 7 天 / 30 天 / 全部） · 花费区间 · 有无快照 · 有无 goal · 标签 | P0 |
| A6 | 排序 | 最近活动（默认，取最后一条 `ts` 或文件 mtime）/ 创建时间 / 消息数 / 花费 / 大小 | P0 |
| A7 | 组合查询 | 过滤条件可叠加，底部 chips 显示当前条件，`esc` 逐个撤 | P0 |
| A7b | **闲置 N 天**（按最近活跃） | 一级过滤，不是靠时间区间拼：「闲置 > 7 天」。`lastActivityAt` = 日志里最后一条带 `ts` 的事件（`message`/`mail`/`compaction`/`task_run`/`checkpoint`…）；**改名/alias 追加的 meta 没有 `ts`，不算活跃**，文件 mtime 也不算（改名会改 mtime）。阈值行 `←→` 步进（1/3/7/14/30/60/90/180 天），也可在搜索框写 `idle:7d`。见 §4.4 | P0 |
| A8 | 内容搜索（后台） | 已有 `/find` 改成后台任务：索引先给元数据命中，正文命中渐进返回、显示进度、可取消、结果缓存到索引 | P1 |
| A9 | 保存的查询（smart folders） | 如「本周 tknet 上的会话」「花费 > $5」「还没命名且只有 1 条消息」 | P2 |
| A10 | 跨机 | 本地为主；bundle 导入后可被索引（见 D7） | P2 |

### B. 看清（详情与预览）

| # | 功能 | 说明 | 优先级 |
|---|---|---|---|
| B1 | 两行行内信息 | 标题行：名称/首句 + 状态徽标（● 运行中 / ★ 收藏 / ▣ 归档 / ⏰ 定时 / ⑂ 子会话）+ 标签；元信息行：short id · 项目/分支 · 消息数 · token · 花费 · 最后活动 | P0 |
| B2 | 详情面板 | `ctrl+o`：完整 meta、模型历史、token 拆分（输入/输出/缓存命中）、花费、消息数与轮数、首次/最后活动、goal、锁（pid）、快照列表、fork 关系、所属定时任务、handoff 记录 | P0 |
| B3 | 正文预览 | `space`：可滚动、可 `/` 搜索、显示 `⟲` 回滚/`✂` 截断/`▣` compaction 分界 | P1 |
| B4 | 快照 diff | 详情面板里看该会话的每次 checkpoint（已有 `~/.tango/snapshots` 的 git 快照），对比/恢复 | P2 |
| B5 | 健康度 | 损坏行（torn JSONL）、缺 meta、cwd 已不存在、孤儿快照/孤儿锁/孤儿 goal 的标记 | P1 |

### C. 操作（单个）

| # | 功能 | 说明 | 优先级 |
|---|---|---|---|
| C1 | 打开/切换 | 已有，保持不变（`enter`） | 已有 |
| C2 | 重命名 / alias | 已有；在面板里同时支持，改名即时更新索引 | 已有+P0 索引同步 |
| C3 | 标签 tags | 支持多个，可过滤、可批量加/删；`ctrl+t` | P1 |
| C4 | 收藏/置顶 pin | `ctrl+p`（面板内），置顶到列表最前 | P1 |
| C5 | 归档 archive | `ctrl+d`：从默认列表隐藏，不删文件；可在过滤里看 | P0 |
| C6 | 删除 → 回收站 | `del`：移入 `~/.tango/sessions/.trash/`，写 manifest；列表里 `trash` 过滤可见 | P0 |
| C7 | 永久删除 | 回收站里 `shift+del`，要求输入 short id 确认；同时提示会连带清理的快照/goal/锁/alias 引用 | P0 |
| C8 | 撤销 | 删除/归档后 30 秒内 `ctrl+z` 恢复（同一 manifest 逆操作） | P1 |
| C9 | 复制 id / 路径 | `y` 复制 short id，`Y` 复制完整路径 | P0 |
| C10 | 在 Finder / 终端打开 cwd | 详情面板动作行 | P1 |
| C11 | 导出 | md / html（已有）/ jsonl / 带快照的 bundle（D7） | P1 |
| C12 | fork / clone | 从某会话再开一个（已有 `/fork`，面板里接上） | P1 |
| C13 | 发给另一个会话 | 接 `/share`、`/send`（已有），面板里选中直接发 | P1 |
| C14 | 重启 / 关闭运行中的会话 | `tango restart <id>`（已有）；面板里显示并可点 | P2 |

### D. 恢复与维护

| # | 功能 | 说明 | 优先级 |
|---|---|---|---|
| D1 | 修复 torn 文件 | 截断到最后一个完整行，原文备份为 `.bak`；`file_holds_content` 已经能识别 torn，这里补修复 | P1 |
| D2 | 补 meta | 缺 meta/id 的文件：用文件名 + mtime 合成 meta（当前 `list` 只是跳过） | P1 |
| D3 | 改 cwd / 迁移项目 | 会话的 `cwd` 可以改（目录改名、换机器后路径不同） | P1 |
| D4 | 重建索引 | `--rebuild`：任何异常都能退回全量扫，结果必须与全扫逐字段一致（测试保证） | P0 |
| D5 | 存储清理面板 | 按项目/年龄/大小排行，列出：空会话、回收站、孤儿快照、孤儿锁、孤儿 goal；dry-run → 勾选 → 清理；等价于现有 `sweep_empty` + `snapshot prune` 的界面 | P1 |
| D6 | 回收站保留期 | 默认 30 天，到期自动清（后台），可关 | P1 |
| D7 | bundle 导入导出 | `tar.gz`：`session.jsonl` + `snapshots/` + `goal.json` + `manifest.json`（版本、校验和）；导入生成新 id（可保留 origin id 便于去重） | P2 |
| D8 | 去重 / 合并 | 同一 cwd + 同一首句 + 时间接近 → 互为「重复」，提示合并（保留较长者，另一个进回收站） | P2 |
| D9 | 审计日志 | `~/.tango/sessions/ops.jsonl`：谁（pid/session）在什么时候删/归档/恢复了什么 | P1 |

### E. 运行态与协作

| # | 功能 | 说明 | 优先级 |
|---|---|---|---|
| E1 | 活会话状态 | `● 运行中`（有活锁）/ `○ 空闲 N 分钟` / `· 已关闭`；运行中显示 pid、当前模型、正在跑的工具（可从 serve 的 hello/状态拿） | P0 |
| E2 | 正在等确认 | 状态徽标 `? 等待授权`，面板里可直接跳过去 | P1 |
| E3 | 正在跑的定时任务 | 与 `tasks.json`/`task-runs.json` 关联，显示「定时任务 X 第 N 次」 | P1 |
| E4 | 预算/花费告警 | 会话级花费与 `budget` 对比，超阈值标黄 | P2 |

### F. 多入口一致

| 入口 | 形态 | 优先级 |
|---|---|---|
| TUI 面板 | 主入口，见 §4 | P0 |
| `tango --sessions` | 加 `--json` `--all` `--cwd` `--since` `--search` `--limit`/`--offset`，输出格式默认不变（有脚本和 agent 依赖） | P0 |
| `tango sessions <cmd>` | `list/preview/rename/tag/archive/rm/restore/export/import/repair/gc`，给脚本与非交互用；所有写操作仍走同一份 core 实现 | P1 |
| serve 命令 | 新 `sessions`（分页+过滤）、`session_detail`、`session_tag`、`session_archive`、`session_trash/restore/purge`、`session_repair`、`sessions_gc` | P0 |
| 桌面端 | 左侧会话列表 + 右侧详情（复用同一 serve 命令，不另写逻辑） | P2 |
| ACP | `session/list` 增加过滤参数；删除类操作暂不暴露 | P2 |

### G. 安全与不变量

- 删除一律先进回收站；永久删除必须输入 short id；**只读模式（`--readonly`）拒绝一切写操作**。
- 批量操作前给出汇总确认（「将归档 128 个会话（最早 2025-11，共 96 MB）」）。
- 同名/alias 唯一性沿用现有规则；改名/删除同步更新索引，且**索引永远可丢弃重建**。
- 索引里不存正文（只存统计与 topic），避免把对话内容复制一份到第二个文件。

## 4. 界面：怎么进入，长什么样

### 4.1 入口（都不新增记忆负担）

1. **`/sessions`（或 `/resume`）不带参数** → 打开管理面板。语义不变：`enter` 仍是「切到这一条」，新增能力全是**额外的键**，`/resume <id>` 照旧直接切。
2. **`Ctrl+P` 命令面板** → `会话…` 一行，与 `/model`、`/mode` 同级。
3. **状态栏右侧的会话 id 按钮**（现有，显示 short id/alias）→ 点击展开当前会话操作菜单：重命名 / 打标签 / 详情 / 导出 / 查看 fork 树 / **管理所有会话…**。
4. **欢迎屏**（空会话时）多一行 `会话：/sessions 打开管理器 · 上次的会话 enter 继续`。
5. **`/tree`** 面板里每行接 `enter` 跳到该会话、`m` 打开它的管理项（复用同一面板的详情/操作，不另做一套）。
6. **CLI**：`tango --sessions`（列表，加过滤参数）与 `tango sessions …`（子命令）。
7. **桌面端**：左侧栏「会话」页签。
8. 面板内的动作行也可以**点击**（与现有 picker 的 hint row 一致：hint 行每个键都可点）。

### 4.2 面板布局

```
╭ 会话 · 2317 个 · 索引 3s 前 ──────────────────────────────── ╮
│ > auth bug                                          ⌘K     │
│ [项目 全部▾] [模型 全部▾] [类型 全部▾] [状态 全部▾]          │
│ [时间 30 天▾] [闲置 7 天▾] [标签 ▾]          esc 撤销条件 │
│ ─────────────────────────────────────────────────────────── │
│ ▍f8c2a4b1e7d3  auth bug: token refresh race      ● 运行中   │
│     tango/main · 34 条 · 120k tok · $0.42 · 3 分钟前        │
│ ▍0ad2040a8182  Model 列表按分组展示                ★ #tknet  │
│    tknet/main · 120 条 · 980k tok · $3.10 · 昨天            │
│ ▍7c1e9b0a33f1  定时任务 "daily ci" 第 42 次         ⏰ ci     │
│    tango/main · 8 条 · 40k tok · $0.05 · 今天 09:00         │
│  …（↓ 到底自动加载下一页）                                   │
│ ─────────────────────────────────────────────────────────── │
│ ↑↓ 移动  ←→ 翻页  space 预览  enter 打开  / 搜索  tab 换列   │
│ ctrl+r 重命名  ctrl+t 标签  ctrl+p 置顶  ctrl+d 归档         │
│ del 删除  ctrl+g 批量  ctrl+o 详情  ctrl+s 排序  ctrl+z 撤销 │
╰─────────────────────────────────────────────────────────────╯
```

- **默认排序**：最近活动优先。40 条上限去掉，改成 200 条一页 + 自动续页。
- **行内信息**做成一屏内可比较的列：状态徽标、项目、消息数、token、花费、最后活动。
- **预览**：终端够宽（≥100 列）时右侧单独一栏；否则 `space` 全屏覆盖，`esc` 返回，位置保持。
- **详情**：`ctrl+o`，同一块区域整页切换，`tab` 在「概览 / 模型与花费 / 快照 / 关系」之间换页。
- **批量**：`ctrl+g` 进入选择模式，`space` 勾选（此时预览改 `p`），底部变成 `已选 12 个 · d 归档 · x 删除 · t 标签 · e 导出 · esc 退出`；选中项跨页保留。

### 4.3 键位（不与其他面板冲突；沿用现有 picker 约定）

| 键 | 作用 |
|---|---|
| `↑↓` / `PgUp PgDn` / 滚轮 | 移动 / 翻页 |
| 输入字符 | 模糊过滤（name/alias/topic/cwd/branch/model/tag） |
| `/` | 进入正文搜索（后台，渐进返回；`esc` 取消） |
| `tab` / `shift+tab` | 在过滤 chips 间移动，`←→` 改值 |
| `ctrl+a` | 项目过滤：本项目 ⇄ 全部（沿用现有语义） |
| `ctrl+b` | 只看本分支（沿用） |
| `ctrl+s` | 排序菜单（最近活动 / 创建 / 消息数 / 花费 / 大小） |
| `space` | 预览（批量模式里是勾选） |
| `enter` | 打开（切换过去） |
| `ctrl+o` | 详情 |
| `ctrl+r` | 重命名（沿用） |
| `ctrl+t` | 标签编辑 |
| `ctrl+p` | 置顶/取消 |
| `ctrl+d` | 归档/取消归档 |
| `del` | 移入回收站；在回收站里是 `shift+del` 永久删除（输入 short id 确认） |
| `ctrl+g` | 批量模式 |
| `ctrl+z` | 撤销上一次删除/归档 |
| `y` / `Y` | 复制 short id / 路径 |
| `esc` | 关面板；有未撤条件时先撤条件 |

### 4.4 闲置会话清理（「过滤出 7 天没用的，全部处理掉」）

这是过滤器 + 批量操作的一个特例，但值得单独立规矩，因为它是唯一**一次可能删掉上千个文件**的动作。

**怎么进**：面板里 `tab` 到 `闲置` chip，`←→` 选阈值（或搜索框敲 `idle:7d`）；列表头上显示
`闲置 > 7 天 · 1265 个 · 271 MB`。此时：
- `ctrl+g` 进入批量，**默认就是「全部筛选结果全选」**（筛选即选区），底部变成
  `已选 1265 个 · 271 MB · d 归档 · x 移入回收站 · shift+x 永久删除 · e 导出 · enter 排除/恢复某项`；
- 不想进批量模式也可以：闲置过滤生效时按 `x` 直接对**全部命中项**操作，`shift+x` 永久删除。

**护栏（自动排除，不进入批量；确认框逐项写出来）**：

1. 当前会话；
2. 活会话（有活锁 / pid 还在 / 正在等授权）；
3. 置顶/收藏；
4. 有未完成 goal 的；
5. `archived` 之外每个 cwd 至少保留最新 1 条（默认开，面板里可关 `keep latest per project`）；
6. 已经在回收站里的不算命中。

本机实测（2026-12-20，按 `lastActivityAt`）：闲置 > 7 天 **1265 个 / 271 MB**，> 14 天 833 / 183 MB，
> 30 天 161 / 10 MB，> 60 天 0（最早的数据是 11-13，才 37 天）。

**确认与撤销**：

- 移入回收站：确认框写 `将移入回收站 1259 个（270.6 MB）· 排除：当前 1 · 运行中 2 · 置顶 3 · 每项目保留 1`，`enter` 确认（`enter` 的默认是**回收站**，不是永久删除）；
- 永久删除：要求输入命中个数（`1259`）或 `DELETE`，并把「将同时清理的快照 X MB、goal N 个、锁 0」列出来；
- 执行后 30 秒内 `ctrl+z` 整批恢复；审计日志一条记录写清条件、阈值、排除项、数量、字节数；
- 只读模式（`--readonly`）和第 2 条里的活会话直接拒绝。

**CLI 同一套（只走 core 的同一实现）**：

```
tango --sessions --idle 7d                    # 只看，不删；默认输出列 idle 天数
tango sessions gc --idle 7d --dry-run         # 只打汇总：命中/排除/字节
tango sessions gc --idle 7d --trash           # 移入回收站（默认动作）
tango sessions gc --idle 7d --purge --yes     # 永久删除；无 --yes 要求 TTY 确认
```


## 5. 与现有 /resume 的兼容

- `/resume`、`/sessions` 仍打开同一个面板，`/resume <id|prefix>` 行为不变；
- `PickerKind::Session` 加字段而非新 kind（分页游标、过滤状态、选中集合、详情页），`HandoffTarget`/`SendTarget`/`TakeoverSource` 共用同一列表实现，只是额外键关掉；
- `tango --sessions` 的默认输出**逐字节不变**（列宽、顺序），新参数显式开启；
- 文档：`docs/handbook.md` 的 `/resume` 行与「Slash-command reference」、`docs/reference.md` 的 CLI / serve 命令表、`README.md` 功能导览同 turn 更新；`/sessions` 已在 `SLASH` 里，新增子命令要补 `tango-guard docs-check` 认得的名字。

## 6. 索引设计（关键实现）

文件：`~/.tango/sessions/index.json`（单文件 JSON，原子写：写 `.tmp` 再 rename）。

每条（不存正文）：

```json
{
  "id": "f8c2a4b1-…", "mtimeMs": 1766…, "size": 25712, "ino": 3812,
  "createdAt": "2026-12-20T01:02:03Z", "lastTs": "2026-12-20T03:04:05Z",
  "cwd": "/Users/lucas/tango", "branch": "main", "name": "", "alias": "",
  "parent": null, "forkOf": null, "kind": "chat|subagent|task|bg",
  "task": "daily ci", "model": "tknet/…", "models": ["…"],
  "messages": 34, "turns": 12, "tokens": {"in": 90000, "out": 30000, "cacheRead": 120000},
  "costUsd": 0.42, "health": "ok|torn|no-meta|missing-cwd",
  "snapshots": 3, "goal": true, "live": false,
  "tags": ["tknet"], "pinned": false, "archived": false,
  "trashedAt": null
}
```

- **读取**：载入索引 → 对目录里每个 `.jsonl` 做一次 `stat`（约 10ms）→ 变化的重新解析并更新 → 返回过滤+排序后的页。
- **写入**：`SessionStore::append/save` 之后更新本进程那份索引条目；其他进程的改动由下一次读取的 `stat` 比对兜住。
- **并发**：更新时读-改-写，允许丢失并发条目（下次 `stat` 会补），不做全局锁；写失败只是索引过期，不影响会话文件。
- **自愈**：JSON 坏了、版本号变了、条目缺失 → 全量扫重建；`tango sessions gc --rebuild` 强制重建。
- **可测**：一条测试对 fixture 目录比较「索引结果」与「全扫结果」，逐字段相等；另有 2500 个仿真会话的性能断言（列表 < 100ms）。
- 规模判断：2500 条 × ~400B ≈ 1MB，全量读进内存过滤足够；不需要 SQLite（也避免引入 rusqlite 依赖）。若将来上万条再说，索引是纯缓存，换实现不动上层。

## 7. 分阶段

### 阶段 1（P0，1–2 天）「能找、能看、能删」
- 索引（含 `lastActivityAt`）+ 增量刷新 + `--rebuild`；`list` 与 serve `sessions` 走索引，分页 200；
- 过滤面板（项目/模型/类型/状态/时间/闲置/标签占位）+ 排序 + 行内 token/花费/状态徽标；
- **闲置 N 天过滤 + 批量回收站/永久删除**（§4.4：一次操作全部命中项、护栏、确认、`ctrl+z`、审计）；
- 详情页（`ctrl+o`）第一版：meta、花费、快照数、锁、goal、fork；
- 归档 + 回收站 + 永久删除（确认）+ 复制 id；
- CLI：`--json` `--cwd` `--since` `--idle` `--search` `--limit/--offset`（默认输出不变）；`tango sessions gc --idle Nd --dry-run|--trash|--purge`；
- 文档与测试：索引一致性测试、picker 测试、批量删除的护栏测试、`docs-check`、UI 截图（按仓库规矩贴图）。

### 阶段 2（P1）「能整理、能修、能清」
- 标签/置顶、批量模式、撤销、审计日志；
- 正文搜索后台化（进度/取消/缓存）；
- 修复（torn、补 meta、改 cwd）、bundle 导出、存储清理面板（空会话/回收站/孤儿快照/孤儿锁/孤儿 goal，dry-run）；
- 运行态细化（等授权、当前工具、定时任务关联）。

### 阶段 3（P2）「跨机与智能」
- bundle 导入、去重/合并、smart folders、预算告警；
- 桌面端会话侧栏、ACP 过滤参数、快照 diff 与恢复。

## 8. 风险与取舍

| 风险 | 处理 |
|---|---|
| 索引与真实文件不一致 | 只当缓存；一致性测试逐字段比对全扫；任何异常自动重建 |
| 多个 tango 进程同时写 | 不做全局锁，`stat` 比对 + 下次补齐；写失败不影响会话 |
| 删除不可逆 | 回收站 + 永久删除要输 id + 审计日志 + `ctrl+z` |
| 全文搜索仍然慢 | 分级：元数据瞬时；正文后台、渐进、可取消；结果落索引 |
| `/resume` 语义被改坏 | 只加键不改默认路径；`/resume <id>` 与 `--sessions` 输出保持不变，有测试钉住 |
| 面板复杂度 | 默认只显示第一屏必须的键；`?` 展开完整键位（沿用现有 hint row 可点击的样式） |

## 9. 需要拍板的三件事

1. **标签/置顶存哪**：会话文件 meta（跟着会话走，但改历史文件）还是旁路 `overlay.json`（不动历史，跨机导出需一起带）。建议旁路。
2. **删除是软删还是硬删默认**：建议默认移入回收站，永久删除要求输入 short id。
3. **先做哪一档**：建议先做阶段 1（索引 + 面板 + 回收站），它能立刻把 2317 条变成可用，并且后续每项都建在它上面。
4. **闲置清理的默认护栏**：建议默认「每项目保留最新 1 条」且默认动作是移入回收站（不是永久删除）；要永久删除时显式 `shift+x`/`--purge` 并输入数量确认。
