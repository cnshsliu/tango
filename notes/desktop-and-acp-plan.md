# Tango 多界面方案：保留 TUI，新增 Tauri 桌面端与 ACP

> 状态：阶段 0、阶段 B（ACP）与阶段 A 的 MVP（Tauri 窗口）已完成（2026-12-09）。日期：2026-12-08。
> ACP 部分依据当天读取的官方文档（初始化、提示回合两页）；传输层、权限请求与工具调用的字段，
> 以及各客户端的现状，来自已有了解，动手前需按官方 schema 复核一次。

## 1. 结论

1. **TUI 不动，继续是第一入口。** 内核（`tango-core`）和 serve 协议原样保留。
2. **桌面端是 serve 的第二个客户端**，不是重写：Tauri 2 窗口 + 网页技术画界面，Rust 后端只做「拉起 `tango serve`、转发 JSONL」。
3. **ACP 是内核的第三张脸**：新增 `tango acp` 子命令，做 JSON-RPC 与 serve 协议之间的适配。一个适配器，不是第二套 agent。
4. 先做一件共享的小事：把 TUI 里「与终端无关」的客户端逻辑抽成一个 crate（`tango-client`），TUI、桌面端、ACP 适配器三方共用。

```
                 ┌────────────┐  ┌──────────────────┐  ┌──────────────┐
                 │ TUI（终端） │  │ Tauri 桌面端      │  │ Zed / JetBrains … │
                 └─────┬──────┘  └────────┬─────────┘  └──────┬───────┘
                       │  tango-client（共用 crate） │ ACP 适配器 tango acp
                       └───────────┬────────────────┘────────┘
                                   │ serve JSONL 协议（stdin/stdout）
                            ┌──────┴──────┐
                            │ tango serve │  ← tango-core，不变
                            └─────────────┘
```

## 2. 现状（方案的出发点）

- `tango-core` 不依赖终端；`tango serve` 是 JSONL 协议，TUI 只是它的一个客户端（docs/reference.md「Serve protocol」）。
- 但客户端逻辑目前**只在 TUI 里**，且 TUI 是一个约 3.1 万行的单文件应用（`tui/src/app.rs` 约 2.7 万行），
  协议帧处理、`?choice` / `?todos` / `?suggest` / `?done` 标记解析、工具行摘要都与终端渲染缠在一起。
- 桌面端若直接另写一份，等于把这些逻辑用另一种语言再写一遍，并且以后每加一个功能要改两处。**这是本方案要避免的头号风险。**

## 3. 阶段 0：抽出共用客户端（其余一切的前提）— 已完成 2026-12-09

范围小、可完全验证，TUI 行为零变化。

| 抽出的东西 | 原来的位置 | 现在的位置 |
|---|---|---|
| 拉起 serve 子进程、请求 id、JSONL 读写线程、`TANGO_BIN` 解析 | `tui/src/child.rs` | `crates/tango-client`（`Child`、`Client`、`Spec`） |
| 协议帧的类型与解析（`hello`、`stream`、`tool_result`、`permission_request`、`result`…） | `tui/src/app.rs` 内散落 | `tango-client`：`frame::Frame` 枚举 + `Frame::from_json` |
| 标记解析：`?choice` 面板、`?todos` 折叠、`?suggest`、`?done` | `tui/src/app.rs` | `tango-core`：`markers`（`directive_pos`、`choice_step`、`todos_items`、`option_*`） |
| 一条工具调用的展示摘要（命令首行、状态、耗时） | `tui/src/app.rs` | `tango-core`：`tool_brief`（`call_summary`、`interrupted`、`fit_call`） |

- 做法：逐块搬，TUI 改为调用，现有 TUI 测试 + 端到端测试保持通过即为验收。
- 已验收：TUI 406 项测试、`tango-core`/`tango-client`/`tango-guard` 测试、`docs-check`、`hook-guard`
  全绿；TUI 行为零变化。
- 留下的：ratatui 绘制、按键处理、终端能力探测，以及 `?choice` 面板与 `?todos` 的**状态**
  （何时开、点哪儿、画成什么）——`markers` 只给语法，`dispatch` 只给帧类型。
- 边界：`Frame::Result.data` 和 `hello.tools`/`hello.keys` 保持 `serde_json::Value`——前者的形状属于
  各条命令（不是协议的帧），后者属于别的层（键位、工具清单）。`Unknown` 保留整帧原始 JSON。

## 4. 阶段 A：Tauri 桌面端

### 4.1 形态

- 新目录 `desktop/`（与 `tui/` 平级，独立 crate，同样被根 workspace 排除，理由相同：target 布局和打包方式不同）。
- Tauri 2：Rust 后端 + 系统 WebView（macOS WKWebView、Windows WebView2、Linux WebKitGTK）里跑静态前端。
- **打包时把 `tango` 可执行文件作为 sidecar 一起带上**：一个安装包同时提供 TUI、serve 和桌面端；
  CI 已经在 6 个目标上构建 `tango`，只需再叠一层打包。

### 4.2 分工：什么放 Rust，什么放前端

原则：**判断与状态在 Rust，只有渲染在前端。**

```
desktop/
  src-tauri/        Rust：窗口、系统事件、调 tango-client
      commands:  start(cwd, resume?) · send(json) · shutdown()
      events:    emit("frame", <serve 的一帧>)
  src/              前端（TypeScript + 轻量框架）
      把帧还原成「会话视图模型」→ 渲染
```

前端里唯一允许的业务逻辑是「帧 → 视图」的整理；标记解析、摘要、权限规则判断一律调 Rust 给出的结果。

### 4.3 最小可用范围（MVP）

必须有，否则不可用：

- 会话列表、切换、新建（对应 `sessions` / `TANGO_RESUME` 重生 serve）
- 对话流：Markdown 回答、思考块折叠、流式输出
- 工具调用行：一行摘要，点开看完整输出；`diff` 用并排视图
- 权限对话框（`permission_request` → `permission`），支持「本会话不再问」
- 中断（`interrupt`），且与 TUI 一样即时生效
- 图片附件、模型与 effort 选择、排队（Queued 面板）
- `?choice` / `?todos` 面板：渲染成真正的按钮和清单

第二批：时间线与回退（`timeline` / `rewind`）、会话分叉、hook 与项目信任提示、系统通知、`/goal` `/loop`。

不做：终端模拟器嵌入、Vim 模式、终端特有的主题与按键配置。

### 4.4 技术选型

| 项 | 选择 | 理由 |
|---|---|---|
| 壳 | Tauri 2 | Rust 直调内核，安装包小；OpenCode Desktop 走的也是这条路 |
| 前端框架 | TypeScript + 一个轻量响应式库（Preact 或 Solid）+ Vite | 体积小，不需要大型框架 |
| Markdown | markdown-it（或 unified）+ 代码高亮 | 成熟；中文排版交给系统字体即可 |
| Diff | 自写一个轻量并排组件 | Tango 的 `diff` 工具输出格式固定，不需要通用 diff 库 |
| 进程模型 | serve 仍是**子进程** | 与 TUI 一致：中断时杀整棵进程树、会话锁、崩溃隔离都靠它 |

### 4.5 风险与对策

| 风险 | 对策 |
|---|---|
| **两套界面功能漂移**：新功能只进了一边 | serve 新增命令/帧时，docs/reference.md 协议表与桌面端的帧登记表必须同时更新；给 `tango-guard` 加一条检查（帧名在三处一致），提交时拦截 |
| WebView 渲染差异（三种内核） | 只用成熟 CSS，不用实验特性；CI 在三个平台各出包并截图比对 |
| macOS 签名与公证、Windows 安装器 | 打包沿用现有 CI 矩阵；签名走已有的 `macos-sign-notarize` 流程 |
| 一次性重写太多 | 严格按 MVP 范围，第二批功能等 MVP 用起来之后再加 |

### 4.6 验证

- 后端命令不依赖窗口即可测：用假模型（`serve_interrupt` 测试里的那套本地端点）跑通「发问 → 工具 → 权限 → 中断」。
- 前端「帧 → 视图」用录制的真实帧做快照测试。
- 每个平台 CI 出包后启动一次，检查窗口能拉起 serve 并收到 `hello`。

### 4.7 工作量

阶段 0 之后，MVP 约 8–12 个工作日的 agent 会话（前端是大头，估计 5–8k 行 TypeScript）。

### 4.8 落地（2026-12-09，MVP 已完成）

- 位置：`desktop/`（`src-tauri` 是独立 workspace、独立 target，与 `tui/` 同理）。
- **与 4.2/4.4 的差异**：前端不做构建——没有 TypeScript、没有 Preact/Solid、没有 Vite，只有
  `desktop/ui` 里的原生 ES 模块和一份 CSS，`frontendDist` 直接指向它。理由：打包链上少一层
  Node（`cargo build` 一个命令就是可运行的应用），改一行样式不用等构建；而这一层确实只需要
  「帧 → DOM」。为了以后换框架不返工，`ui/view.js` 是纯视图模型（无 DOM，`node --test` 覆盖），
  `ui/markdown.js` 先转义再格式化（模型的输出当不可信输入）。
- **分工按 4.2 落实**：`?choice` / `?todos` / `?suggest` / `?done` 由 `tango_core::markers` 读，
  工具行摘要由 `tango_core::tool_brief` 给，两者都经 Tauri 命令（`markers`、`brief`）交给页面；
  页面只决定「落在会话的哪里」。
- **可测性按 4.6 落实**：`Backend` 接受 `Emit` 而不是 `AppHandle`，所以没有窗口也能跑——
  `tests/desktop.rs` 用真 serve + 假模型跑「打开 → 提问 → 工具 → 权限 → 回答 → 中断」（1.5 s 内）
  和会话切换（`_epoch` 标记，旧子进程的迟到帧被丢弃）。前端 `?` 上述两个纯模块有 13 项 node 测试。
- 前端命令面仍是 serve 的 JSON 行（`prompt`、`permission`、`interrupt`、`history`、`sessions`、
  `models`、`permissions_add`、`set_model`、`set_mode`、`steer`），前端自己编号，协议没有新增。
- 未做：时间线与回退、分叉、hook 与信任提示、`/goal` `/loop`、系统通知、`bundle.active`
  仍为 false（`cargo run` / `cargo build` 可用，`tauri build`、签名、公证与 sidecar 打包是下一步），
  以及 4.5 里那条「帧名三处一致」的 guard 检查（现在靠 `tests/schema.rs` 与 TUI 测试各自盯一侧）。

## 5. 阶段 B：ACP 适配器（`tango acp`）

### 5.1 它是什么

ACP（Agent Client Protocol，Zed 发起，goose、Gemini CLI、JetBrains 等支持）是一个开放的
「界面 ↔ agent」协议：agent 作为子进程，在 stdin/stdout 上讲 JSON-RPC。
支持 ACP 的编辑器可以**不装 Tango 的任何界面**，直接把 Tango 当后端用。

对 Tango 的意义：**一次适配，换回一批现成界面**，而且这些界面的质量是别人维护的。

### 5.2 结构

- `tango acp`：一个薄适配进程。上线是 ACP 的 JSON-RPC，下线用 `tango-client` 拉起并驱动一个 `tango serve`。
- 一条 ACP 连接对应一个 Tango 会话（最简单，也够用）；`session/load` 用 Tango 的会话 id 恢复。
- 协议类型用社区 Rust crate `agent-client-protocol`（schema 由官方定义生成）；它同时是测试里的参考客户端。
  若其版本落后于需要的字段，则改为手写 serde 类型，并保留同一个 crate 做一致性对照。

### 5.3 映射表

| ACP（客户端 ↔ Tango） | serve（Tango ↔ 内核） | 说明 |
|---|---|---|
| `initialize` | `hello` | 协议版本 1；声明 `loadSession`、`session.resume`、`session.list`、`image` 提示能力；不声明 `fs` / `terminal` 客户端能力（Tango 用自己的工具） |
| `session/new`（`cwd`） | 以该 cwd 拉起 serve | 回一个 Tango 会话 id |
| `session/load` / `session/resume`（`sessionId`） | 以 `TANGO_RESUME=<id>` 拉起 serve | 随后把 `history` 回放成 `user_message_chunk` / `agent_message_chunk` / `tool_call*` |
| `session/prompt`（内容块） | `prompt`（文本 + 图片路径） | 文本、图片；`resource` 块转成带文件引用的文本 |
| `session/update: agent_message_chunk` | `stream` 的文本增量 | 每条助手消息一个 `messageId` |
| `session/update: agent_thought_chunk` | `stream` 的思考增量 | |
| `session/update: tool_call` + `tool_call_update` | `tool_call_start` / `tool_result` | `kind` 按工具名映射：read/grep/find → `read`，write/edit → `edit`，bash → `execute`，task → `other`；结果进 `content`，原始输入输出进 `rawInput` / `rawOutput` |
| `session/request_permission` | `permission_request` → `permission` | 选项：允许 / 拒绝；「本会话不再问」作为扩展选项放在 `_meta.tango` |
| `session/cancel` | `interrupt` | 必须返回 `stopReason: cancelled`，不能是错误 |
| `session/prompt` 的结果 | `result` | `stop` → `end_turn`；`aborted` → `cancelled`；`content_filter` → `refusal`；工具轮数达上限 → `max_turn_requests`；其余 → JSON-RPC 错误 |
| `session/update: usage_update` | `turn_end` 的用量与费用 | |
| `session/update: notice` | `notice` | 客户端未声明该能力时，降级为一条助手消息 |
| `available_commands_update` / `current_mode_update` + `session/set_mode` | 斜杠命令清单 / `set_plan` | 模式：默认、计划 |
| 扩展 `_meta.tango.*` | `predict`、`task_progress`、`retry`、`diagnostics`、`?choice` / `?todos` | ACP 明确允许用 `_meta` 放扩展；不认识 `_meta` 的客户端照常工作 |

### 5.4 验证：全自动，不靠人工在编辑器里点

四层，全部进 CI，任何一层红了都不能合并：

1. **映射黄金测试**（单元）：录制一段真实的 serve 帧，断言适配器输出的 JSON-RPC 逐字节稳定；
   反向（ACP 请求 → serve 命令）同理。新增映射必须先加一对样例。
2. **schema 一致性**：适配器发出的每一条消息，都再用官方 `agent-client-protocol` crate 的类型
   反序列化一遍。发得出去但官方类型读不回来的，就是不合规范。
3. **协议往返**（端到端，真实进程）：测试扮演客户端，拉起真实的 `tango acp` 二进制，
   后面接真实 `tango serve` 和本地假模型，跑完 初始化 → 新建 → 提问 → 流式 → 工具 →
   权限往返 → 中断（必须在 1.5 s 内返回 `cancelled`）→ 载入恢复。中断的时延也在这里断言。
4. **参考实现对照**：客户端一侧不用测试里手写的解析，而是用官方 crate 的客户端类型来发和收；
   适配器因此始终对着「真实客户端会怎么讲」在测，而不是对着自己想象中的协议。

真实编辑器（Zed 等）的手工冒烟不再作为验收条件，只作为可选的补充。

### 5.5 工作量

约 2–3 个工作日的 agent 会话（依赖阶段 0 的 `tango-client`）。

### 5.6 落地（2026-12-09，已完成）

- 位置：`crates/tango-acp`（lib + `tango-acp` 测试用二进制）。`tango acp` 在 `tui/src/main.rs` 的
  `entry()` 最前面分流，直接跑库里的 `serve_stdio()`，不碰终端；打包的 `tango` 因此自带这张脸，
  安装包不加文件。
- 协议类型手写（`src/wire.rs`），字段逐个对照 `agent-client-protocol-schema` 1.23.1；
  该 crate **只作为 dev-dependency**，把适配器写出的每一行读回来（`tests/schema.rs`）。
  没引入官方 SDK：它是 async 连接驱动（tokio/futures），而这里只有两个同步通道。
- 映射在 `Adapter`（纯状态机，返回 `Intent`），IO 外壳只做「读客户端 / 驱动 serve / 写回」，
  所以映射能逐字节测（24 项单元测试 + 2 项 schema 一致性）。
- 端到端（`tests/e2e.rs`，真 `tango serve` + 假模型）：初始化 → 新建 → 提问 → 流式 → 工具 →
  权限往返 → 结束 → 载入回放；取消在 1500 ms 内返回 `cancelled`；stdin EOF 干净退出。
- 与 5.3 的差异：`session/request_permission` 只给「允许一次 / 拒绝」（`_meta.tango` 里仍列出
  `always` 会存下的规则）；`_meta` 扩展统一成一条自定义通知 `_tango/event`（ACP 允许 `_` 开头），
  而不是塞进各自的字段；`?choice` / `?todos` 暂不进面板，按原文留在回答里。

## 6. 建议的顺序

1. **阶段 0**（共用客户端）——小、无风险、其余都依赖它。
2. **阶段 B**（ACP）——比桌面端小一个量级，却立刻让 Tango 出现在 Zed 等编辑器里；也是对「serve 协议是否真的与界面无关」的一次检验。
3. **阶段 A**（Tauri MVP）——最大的一块，放在协议边界被 ACP 验证过之后，返工最少。

如果你想先看到自己的桌面窗口，A 与 B 可以对调，两者互不依赖（都只依赖阶段 0）。

## 7. 明确不在本方案内

- 重写或削减 TUI 的任何功能。
- 把 serve 改成在桌面端进程内运行（放弃了进程隔离，得不偿失）。
- 自绘整套界面（egui / iced）：工作量数倍于 Tauri，且 agent 并不需要自绘编辑器。
- 手机端、网页端：serve 协议支持，但界面不在本轮范围。

## 8. 需要你定的事

- 顺序：按「0 → B → A」还是「0 → A → B」。
- 桌面端名称与界面语言：默认跟随 `set_language`（中/英），名称沿用「Tango」。
- MVP 范围是否就按 4.3 的清单，还是有必须加/可以砍的。
