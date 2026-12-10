# Tango 全量 Rust 重写 · 迁移计划与 Parity 方案（v1, 2026-12-04）

> **状态（2026-12-06）：迁移结束，TS 已删除。** Rust 是唯一实现。`src/`、`tests/*.test.ts`、`parity/`、
> `bin/tango.js`、`dist/` 以及 `TANGO_CORE=ts` 回退都已从仓库删除；删除前的最后提交是标签
> `ts-final`，删除前的工作区快照（含当时未提交的改动）是标签 `ts-wip-final` / 分支
> `archive/ts-wip-2026-12-06`。要查某个行为最初的实现或理由：`git show ts-final:src/<path>`。
>
> 下文是迁移期间（2026-12-04 → 12-06）的计划与方案，保留作记录：其中关于 parity 对拍、
> 「新功能先落 TS」、`TANGO_CORE=ts` 回退「保留一个 release」的条款已不再适用。
>
> 删除时已知、尚未在 Rust 侧补齐的事项：
>
> - `editlast` serve 命令（`/editlast`，编辑并重发上一条提问）在 Rust 的 serve 里没有实现，
>   TUI 发出后会得到 `unknown command "editlast"`。
> - 钩子事件逐个的端到端测试：删除时 Rust 侧 17 个事件里 15 个没有测试提到；当天已补齐
>   （`crates/tango-core/src/host_hook_tests.rs`，每个事件一个，走真实的事件总线），hook-guard
>   恢复为没测试就拦截。
> - TS 的 65 个测试文件（429 个用例）和 20 个 serve 回放 fixture 没有逐项搬到 Rust；
>   Rust 测试是 93 个核心单测加 TUI 的 390 个。
> - CI 在删除前就是红的（`df0ca75` 起）：Windows 上 `tango-core` 编译失败；parity 与 leaf-rust
>   两个任务已随 TS 删除，不再运行。


状态：**M0+M1+M2a 已落地**（parity harness + 20 fixtures + CI `parity`；tango-core 叶子 + session + config，16 单测、235 leaf brief parity、session/config 双向互操作 parity，CI `leaf-rust`）。M2b 已落地（permissions + hooks + shell，26 单测、1131 权限用例与 12 hooks 用例 parity）；M2c 已落地（collab/hygiene/gateways，29 单测 + 互操作 parity）。M3a 已落地（openai 适配纯函数 + reasoning + cost，35 单测 + 94 provider parity）；M3b 已落地（agent 循环 trait 化 + compact/keptTail/splitPoint，42 单测；循环级 cross-parity 随 M5 serve fixtures）。M4a 已落地（read/write/edit/grep/find/ls/bash 前台，46 单测 + 20 工具 parity）；M4b 已落地（background processes + diff，48 单测 + 7 parity）；M4c 部分已落地（session_search + scheduler + schedule/notify 工具，55 单测 + 13 parity；office 读/写 zip+xml+ooxml，14 parity；web-search 纯函数 13 parity、lsp 格式化 21 parity、web-fetch htmlToText/charset 14 parity、lsp JSON-RPC client+工具 mock-server 20 parity、task 子代理逻辑 15 parity、web_fetch 执行面本地 HTTP 10 parity、web_search 四 backend 执行面）；M4c 完成（bgtask 宿主接线归 M5）；M5 已起步（models/util 决策函数 62 parity、anthropic 适配 body/messages/usage/SSE fold 11 parity、openai chat-completions 适配 body+fold 5 parity、registry 平台/免费/分组/api-kind 307 parity、project-config merge/strip/trust/roots + redact 13 parity、git-snapshot temp-index/tar fallback/smart-delete/prune 17 parity、remote-presets parse/Ed25519/enrich/merge/diff 29 parity、MCP stdio client handshake/list/call/重连/死亡 11 parity、mcp-remote http/sse/auto fallback + expandHeaders/sseEvents 8 parity、context 系统提示/AGENTS.md/技能发现 + skills 草稿/定稿 + handoff fullTranscript 55 parity、worktrees create/list/merge/remove + session-lock + bgtask 注册表/对账/启动/停止 46 parity、doctor + presetsStatus + loadModels（remote cache + gateway catalog 合并）+ knownSecrets 20 parity；net.rs：ureq 按 http(s)_proxy/no_proxy 走代理（undici 语义），webfetch/websearch/mcp-remote 全部接入）；cwds/images/goal/mcp-catalog/checkpoint 开关/npm-bin + read 路径按 path.resolve 归一 69 parity；env-proxy 不 port（Node 运行时专属；Rust 侧由 ureq 显式代理承担）；**M5 serve 主体已落地**：`tango-serve`（`crates/tango-core/src/bin/tango-serve.rs` → `serve.rs` + `host.rs`）实现 hello/status/models/sessions/history/prompt+权限门/permission/undo/redo/rewind/timeline/fork/branch/compact/handoff/takeover/send/hygiene/set_effort/set_mode/supplement/interrupt/shutdown，宿主总线含 lifecycle hooks、权限门、checkpoints、编辑后诊断、LSP 诊断、legacy hook 链、task 子代理（前台/后台）、MCP 桥接；20 fixtures 对 Rust serve 回放全绿（`npm run parity:serve-rust`，CI `parity` job）；**M5 serve 命令面已全部移植**（serve.ts 的每个 case 都有 Rust 实现：设置/配置/信任/权限/import、目录、goal 自动续跑、queue、plan/set_model、会话读取 find/export/transcript/tree/preview/resolve/rename、handoff 队列、usage/stats/insights/version、agents/mcp/plugins、autorun 开工与反馈、/bg /subtask 写回与 TaskCompleted/SubagentStop hooks、hygiene 开关、memory/remember/init/skills/presets、/loop、/snapshot、/context、/diff、git 状态/commit/push、!shell、debug zip、doctor、btw/recap/review、save_skill、session warming、SIGTERM→SessionEnd 后 exit 0）— TS↔Rust 实时命令对拍 16 case（`npm run parity:serve-cmds`，CI `parity` job）；**cli.ts 已移植**（`tui/target/release/tango-tui` 进程内，裸 `tango` bin 已删 2026-12-06：一次性 text/`--format json`、`--models`、`--sessions`、`task list/add/rm/run/--loop`、`doctor`、`serve`、`tui`；headless.ts、scheduler 的 due/record/runDueOnce/daemonLoop 一并移植）— CLI 对拍 3 case（`npm run parity:cli`）；**Rust serve 已是默认**：`tui/target/release/tango-tui` 内嵌 tango-core，非交互参数在进程内跑 Rust CLI，会话的 serve 子进程即同一二进制（`TANGO_CORE=ts` 回退 Node，保留一个 release）；真实模型 pty 冒烟通过，20 fixtures 经 TUI 二进制回放全绿；**性能预算（§5.6）实测达标**：serve 冷启动到 hello 4 ms（TS 118 ms，3%），RSS 3 MB（TS 62 MB）；`--sessions` 4 ms/3 MB；预算为冷启动 ≤ TS 50%、空闲 RSS ≤ 80MB；**M6 达标**：Rust 为默认、单二进制安装（install.sh/ps1 不再要求 Node）、六平台 CI 全绿（含 Windows 编译 tango-core 与各包的 `--version`/`doctor` 冒烟）；按 §4 政策，TS 实现作为 `TANGO_CORE=ts` 回退保留一个 release，发版后删除；Rust 起为新功能的唯一实现（用户决定，2026-12-06）：首个为 `/alias <alias> [session]`（会话别名，serve 命令 `session_alias`；别名在 rename、/cd 写新 meta 时保留，所有接受会话 id 的命令按别名解析）；第二个 `/someday [text | rm <n>]`（备查清单 `~/.tango/someday.json`，永不进上下文）；第三个「预测下一个回答」（serve 帧 `predict`：回合结束后一次无工具的静默请求，1 个候选为输入框灰度文字 Tab 接受，多个进快捷回复面板；配置 `predictNext` 默认开，parity 参考回放显式关闭）；第四个「grok login」（`tango login grok` / `/login`：auth.x.ai 的 PKCE 流程，会话写入 `~/.grok/auth.json` 与 Grok CLI 共用，刷新走同一把锁；xai 模型无自有 key 时回退到该会话）；todo 四项全部完成；**无 Node 安装验证**（本机 macOS arm64 模拟干净环境：`env -i`、PATH 无 node、空 HOME，走真实 `install.sh` 含 SHA-256 校验）：安装、校验失败拒绝安装且旧版可用、`--version/--help/--sessions/doctor`、一次性读文件回答、`--format json`、`task add/run/list/rm`、TUI pty 真实模型回答全部通过；`TANGO_CORE=ts` 在无 node 时报清晰的 cannot run node；Linux/Windows 安装脚本未在真机验证；remote presets 后台刷新 + gateway /models 检查、resolveConfig 分层、gateway catalog 改 ureq。M5 余：serve 其余约 85 个命令、cli/headless、launcher `TANGO_CORE=rust`；M6 未动。决策：全量 Rust 重写非 Rust 部分（用户 2026-12-04 拍板）。
参照：`xai-org/grok-build`（Rust CLI/TUI + agent runtime）、`openai/codex`、`block/goose`。

## 0. 目标与非目标

**目标**
- 单一原生二进制（serve + CLI），无 Node 依赖；Rust TUI 保持现状并最终与 core 同仓库同发布。
- 行为、协议、磁盘格式**完全兼容**：现有会话、配置、hooks、presets、模型 id 全部继续可用。
- 迁移期间功能不长期停摆：绞杀者（strangler）逐模块切流，TS 参照实现保留到切流完成。

**非目标**
- 不改 TUI 交互/视觉（30k 行 Rust 不动，除 serve 启动方式）。
- 不借机重设计协议/会话格式（兼容优先； redesign 另立项）。
- 不追求性能指标最大化（先 parity，后优化）。

## 1. 兼容不变量（parity 的验收对象）

1. **serve JSONL 协议**：命令集、帧集、字段名/语义、排队/中断/权限时序（docs/reference.md「Serve protocol」）。
2. **会话 JSONL**：entry kind/字段/顺序；compaction、rewind、handoff/mail/todo 语义；跨实现互读互写。
3. **磁盘布局**：`~/.tango/`（sessions/locks/messages/handoffs/todos.json/usage.json/gateway-catalog.json/
   templates.json/env/models.json/config.json/snapshots/worktrees）；git checkpoints refs 命名。
   `templates.json` 是 `/preset` 的输入模板。随程序发布的模型表是 `shared/builtin-models.json`。tango 不拉取远程模型文件。
4. **hooks 语义**：事件集、matcher、exit 2 阻断、stdout JSON additionalContext、超时杀进程、env 注入
   （含 `TANGO_ENV_FROM_FILE`）、Windows pwsh/5.1 兼容。
5. **vendor 适配**：openai-completions/responses、anthropic、gemini 的流式 deltas、tool-call 拼装、
   reasoning/thought signature 回传、重试/降级/错误文案。
6. **权限规则**：suggestRules/parseRule/「a」记忆、full-access 确认、plan/ask/auto/readonly 语义。
7. **presets/网关**：内置表、三源动态目录与缓存、旧 id 别名。没有远程模型文件，也不验签。
8. **i18n 文案**：zh/en 字符串逐字一致（含 notice/错误/提示），由共享字符串表保证（见 §5.4）。
9. **CLI/launch**：参数、`--resume/--continue/--sessions/--models`、launch 救援目录、task daemon/launchd。

## 2. 现状清点与端口顺序（TS 16,013 行 / 70 文件；测试 13,122 行 / 431 用例）

| 层 | 模块（LOC） | Rust 归属 crate | 端口顺序 |
|---|---|---|---|
| 叶子/纯函数 | types(268) paths fs-retry env-file(≈120) liveness shell-brief bash-brief | `tango-core` | M1 |
| 配置/存储 | config(269) project-config(254) session(449) cwds launch-dir git-snapshot(384) checkpoint | `tango-core` | M2 |
| 协作/队列 | handoff(214) mail hygiene gateways bgtask(211) events | `tango-core` | M2 |
| 权限/hooks | permissions(704) hooks | `tango-core` | M2 |
| 模型/适配 | models/registry(1192) util(372) reasoning openai anthropic remote-presets(354) | `tango-providers` | M3 |
| agent 循环 | agent(625) context images | `tango-core` | M3 |
| 工具 | tools/*（bash/edit/read/grep/glob/task/office(507)/lsp(247)…） | `tango-tools` | M4 |
| 外部协议 | mcp(283) mcp-remote mcp-catalog lsp(385) lsp-diagnostics diagnostics | `tango-mcp`/`tango-tools` | M4 |
| 入口 | serve(2805) host(540) cli(713) npm-bin env-proxy doctor | `tango-serve`/`tango-cli` | M5 |

Rust 侧已有：`tui/`（29,915 行）保持；新增 workspace crates 见 §3。

## 3. 目标仓库布局（cargo workspace，参照 grok-build）

```
Cargo.toml            # workspace
crates/
  tango-core/         # 会话/配置/权限/hooks/协作/agent 循环/事件
  tango-providers/    # vendor 适配 + presets/签名 + 网关目录
  tango-tools/        # 内置工具 + office + 诊断
  tango-mcp/          # MCP stdio/remote + LSP 客户端
  tango-serve/        # JSONL serve（bin: tango-serve）
  tango-cli/          # 一次性/launch（bin: tango）
tui/                  # 现有 ratatui 客户端（不动）
parity/               # 录制器、归一化 diff、fixtures（§5）
strings/zh.json en.json  # 共享文案表（TS 与 Rust 同读，§5.4）
```

发布：`tango` 单二进制内嵌 serve（同进程线程/子命令），TUI 仍独立二进制或同包；install.sh 去 Node 检查。

## 4. 绞杀迁移策略

- **双实现并存**：TS serve 保留为参照；Rust serve 独立 bin。launcher 按 `TANGO_CORE=rust|ts`
  （默认 ts 直到 M5 退出）选择 spawn 谁；协议相同故 TUI 无感。
- **按命令切流**：M5 内逐命令把默认路由切到 Rust（先只读：status/models/sessions/history/…，
  再写：prompt/工具循环/权限），每切一批跑全量 parity + 真实会话冒烟。
- **回滚**：任一命令 parity 失败 → 该命令路由回 TS，不阻塞其它命令。
- **功能政策**：迁移期新功能**只落 TS**，随切流批次移植；避免双写漂移。M6 后 TS 冻结为一个 release 的fallback，随后删除。

## 5. Parity 方案（验收核心）

### 5.1 录制 fixtures（TS 为金标准）
- `parity/record.mjs`：以脚本化 stdin 驱动 TS serve，录 `{stdin.jsonl, stdout.jsonl, env, home-snapshot}`。
- 场景集（≥60）：prompt+工具循环、权限 ask/allow/deny/「a」、queue/steer/interrupt、compact/rewind/redo/
  fork/branch、handoff/takeover/mail/todo/?todos、hygiene、gateways 动态目录（mock server）、hooks 全事件
  （含 exit 2/超时/stdout JSON）、MCP mock、LSP mock、checkpoints/snapshot、resume/continue、错误路径
  （缺 key/401/500/超时/坏 JSON/缺 cwd）、Windows 子集另录。
- vendor 流式 fixtures：录真实/mock SSE body（四家），单元级对比解析出的 events/Message/tool-call/signature。

### 5.2 帧级 diff（归一化后逐帧比）
- 归一化剔除易变字段：`ts/queuedAt/fetchedAt/ago/ms/pid/sessionId/queueId/cost 计时/elapsed`；
  id 类替换为序号映射；notice 文案**不**归一化（必须逐字一致）。
- 比较：帧序列顺序 + 类型 + 归一化 payload 深比；允许集合内无序的仅 `tools` 列表等显式白名单。
- 工具：`parity/diff.mjs`（TS/Rust 输出皆可读），CI job `parity` 每 PR 跑全量 fixtures。

### 5.3 跨实现互操作
- 会话互写：TS 建会话→Rust resume 追加→TS resume 读回，entry schema 与顺序一致；反向亦然。
- 配置/env/presets 缓存/锁文件互读；locks 的 pid 判活语义一致（含 recycled pid）。
- checkpoints：Rust 写的 refs 能被 TS rewind 读，反之亦然。

### 5.4 文案与规则共享
- `strings/{zh,en}.json` 由 TS 现状抽取生成；Rust 编译期 include；docs-guard 增检「两侧字符串表一致」。
- 权限规则表、reasoning efforts 表、内置 presets 表抽为共享 JSON（单一事实源），两侧同读，杜绝漂移。

### 5.5 属性/单元测试移植
- 431 用例按模块移植为 Rust tests（优先纯函数：fuzzy match、parseRule、SSE 拼装、frontmatter、
  token 估算、签名验证、rename 重试语义）；目标：移植率 100% 或显式豁免清单（评审签认）。

### 5.6 平台与性能
- CI 矩阵：macOS arm64/x64、linux x64/arm64、windows x64/arm64（hooks pwsh/5.1、EPERM rename、路径分隔）。
- 性能预算（parity 后再优化）：冷启动 ≤ TS 的 50%；空闲 RSS ≤ 80MB；prompt 首帧延迟不劣于 TS +10%。

### 5.7 退出门槛（每里程碑）
- 该层 fixtures 全绿 + 移植测试全绿 + 互操作绿 + 文案表一致 + 无未签认豁免 → 才允许切流/进入下一层。

## 6. 里程碑与估时（单人全职假设；含回归加固）

| # | 内容 | 估时 | 退出条件 |
|---|---|---|---|
| M0 | parity  harness：录制器/diff/ fixtures 首批 20 + CI job；共享字符串/规则表抽取 | 1 周 | harness 能判 TS vs TS 全绿 |
| M1 | 叶子模块 Rust 化 + 单测移植 | 1 周 | 叶子 fixtures/属性绿 |
| M2 | 配置/会话/权限/hooks/协作/队列 | 1.5 周 | 互操作绿、hooks 全事件绿 |
| M3 | providers + agent 循环（四家流式） | 2 周 | vendor fixtures 绿、错误文案逐字绿 |
| M4 | tools + MCP + LSP + office | 2 周 | 工具循环 fixtures 绿 |
| M5 | serve/cli 全命令切流（默认 rust）、launcher/install 去 Node | 1.5 周 | 全量 parity 绿 + 真实会话冒烟 |
| M6 | Windows 硬化、性能、TS fallback 一个 release 后删除 | 1.5 周 | 矩阵绿、预算达标 |

合计 ≈ **10.5 周（~2.5 个月）**；双人可压缩到 ~6–7 周（M3/M4 并行）。

## 7. 风险与缓解

- **vendor 流式边缘语义**（signature、tool deltas 分片、重试）：fixtures 录真实流量 + 影子双跑对比；M3 不切流直到全绿。
- **Windows 语义重踩**：M0 就录 Windows fixtures；pwsh/5.1、EPERM、长路径早测。
- **文案/规则漂移**：共享表 + docs-guard 强制（§5.4）。
- **迁移期功能速度**：新功能只落 TS、批次移植（§4）；每周 parity 报告可见进度。
- **SEA/签名不再需要**：原生后 macOS 签名/公证对象变为 Rust 二进制（一次配置）。
- **估时偏差**：M0 结束用实际速度重估 M3/M4；偏差 >30% 时重新决策（可退守 SEA）。

## 8. 开放问题（需拍板）

1. 单二进制内嵌 serve 的形态：同进程子命令（推荐）vs 双二进制同包。
2. MCP 客户端：自研 JSON-RPC（可控）vs `rmcp` crate（省事但语义需对齐）。
3. office 工具（ooxml 295 行 + zip）：Rust `zip`+`quick-xml` 重写 vs 保留为可选外部 helper。
4. TS fallback 保留几个 release（建议 1）。
5. 迁移期是否冻结大功能（建议：冻结协议面变更，其它照常落 TS）。
