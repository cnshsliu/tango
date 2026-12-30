# 3D HQ 独立验收记录

范围：当前工作树的 `crates/tango-swarm/src/swarm_tui.rs`、`swarm_tui/owner.rs` 与 HQ。按操作而非按键对照；不把 CLI 的所有子命令视作 TUI 功能。**不是浏览器端到端通过报告。**

证据分层：E = 临时 SQLite + 真实 Runtime Engine 线程的 `dashboard_call`，不经过 HTTP 认证和白名单；J = Node 数据/面板回归（含可控的 RPC 替身）；R = Rust TUI 或领域测试；S = 仅静态核对空间入口。所有空间入口的实际点击仍需浏览器验收。

| TUI 操作 | HQ 对应入口（S） | 已核证内容 |
|---|---|---|
| Tab、1–4、上下/jk、刷新 r | 目录/传送、白板、审批桌、活动大屏、控制台刷新 | J 目录数据；R 切页、刷新与长列表。未实测焦点、键盘与触摸 |
| 1 项目、成本、状态，p 暂停/恢复 | 总裁室 → 管理与诊断 | E 状态、暂停原因、预算读回及审计 |
| 2 任务、负责人、风险、尝试 | 任务传送条目、白板 → 任务详情 | J 任务报告；风险/负责人在目录条目，不假定白板列表列齐全 |
| 重试耗尽提示 | 白板 → 受控重试 | E 真实失败耗尽、只增一次、重复拒绝、审计；R 手动暂停不能自动恢复 |
| 3 审批 a/d、y 确认或取消 | 审批桌 → 批准/拒绝 → 原因 → 二次确认 | E 各自批准与拒绝、两线程相反决定仅一胜，重启后按审批 ID 仅一条决定且理由/决定人一致；J 重排、返回、关闭、重复点击、丢响应 |
| 4 活动、v 原始事件 | 活动大屏 → 查看原始事件、筛选、历史 | E 项目范围审计；J 翻页与摘要。未验证浏览器实时跟随 |
| h chat/supplement/steer、回执 | 成员工位 → 私聊/补充/纠偏 | E 发送、消息列表与事件数；J 回复关联，未启动真实工人 |
| h meeting/broadcast/decision | 会议桌 | E 二人会议、广播收件人数、决策版本及讨论审计 |
| h pause/resume/take/show | 人工工位 | E 暂停、接管临时工作区、接管中拒绝恢复、交还后恢复 |
| h review/partial/plan/abandon + CLOSED | 人工工位 → 交还 | E 未确认关闭拒绝、abandon 与审计；R 四种结果和写入者互锁 |
| q / Ctrl-C | 关闭页面；关闭弹窗并不终止 Runtime | S，无需补运行时关闭权限 |
| TUI 之外的项目管理 | 总裁室 → 新建项目/诊断 | E 预览不落库、创建、预算、协调器状态、取消、重启读回。未验证执行器启动、验收完成、归档/恢复等扩展生命周期 |

## 第一人称双臂

第一人称下双手默认空置。点击画布取得焦点，拖动或漫游，使准星直接对准 2.5 米内可见的成员身体（不是屏幕或椅子）。单按 R 奖励、P 警告，右手从下方取出红金「金鸿特饮」瓶递给成员，成员接瓶、开盖、仰头喝；或举起圆钝充气玩具狼牙棒挥下，命中压扁回弹，成员摇头。连续点 P 可在回弹中接下一击（最多预存一击），停下自动收起。动作期间保持瞄准，换目标、被挡或越距即失效；仅交瓶或击中瞬间通过 Owner 私聊发送。画布聚焦时按 B 静音或恢复开盖、咚咚咚和回弹音效；系统减弱动效设置抑制弹跳与抖动。演示办公室只演动作。切换动作先收旧物，Esc、失焦、切换视角或场景取消未发出的动作；已发消息无法撤回。鼠标和 E 仍用于查看。输入法、组合键、长按重复、弹窗和俯视不触发动作。

隔离回归：`node --test crates/tango-swarm/tests/hq-art.test.mjs` 使用离线 Babylon 几何验证空手、切换、复位、遮挡、距离与锁定，不连接 Runtime。浏览器验收需另核对移动轻摆、焦点和 Owner 回执。

### 奖惩专项：分层复现（非整链通过报告）

先执行下节的隔离环境设置（到 `mkdir -p "$TANGO_HOME"`），在无真实密钥、无现有服务的独立测试机从仓库根执行：

```sh
node --test crates/tango-swarm/tests/*.test.mjs
cargo test --offline --locked -p tango-swarm --test dashboard hq_runtime
cargo test --offline --locked -p tango-swarm --test model_proxy_runtime hq_feedback_is_task_mail_with_real_receipts
node crates/tango-swarm/tests/hq-feedback-ego.mjs
```

- Engine 用临时数据库，检查另一项目、同项目其他成员、伪造发送者/会话、自定义文案和缺任务均拒绝；有效警告合并且任务不变，重启重试合并键不重复入队，发件人、收件人、任务和数量可读回。沿用管理与协作回归。
- 模型代理测试自行启动临时 Runtime、临时成员会话及回环 SSE 替身，只注册测试值。检查首轮模型请求两种文案各一次、下一工具轮不重注入、两条投递/已读按消息关联模型动作，显式警告回复反向关联，未请求暂停。不是外部模型或真实员工行为证明。
- ego 脚本要求 Node 22、ego-browser、WebGL 和允许本地监听。仅在随机回环端口提供白名单静态资源，使用随机命名服务和独立任务空间；**不连接 Dashboard**。内存副本替换 fetch、瞄准工位角色并以 50 ms 步进真实 HQ 帧，按键走浏览器。演示先断言零调用，再用合成在线项目验证 Esc、俯视、接触前断线、接触才发及丢响应刷新不重发。正常完成关闭本次任务空间。`target/hq-shots-*/01-empty.png` 至 `08-restored.png` 逐张核对双臂、右手递瓶、交接、饮用、换棒、压缩、回弹和恢复。控制台记录 Web Audio 调度：交接后约 350 ms 开盖，命中帧起 0/83/166/180 ms 三击和回弹，B 静音不再调度。不等于听感、真实帧率或手动瞄准验收。

本次隔离工作树：Node 32/32（含 1、3 人房间传送点实际射线），ego 脚本语法通过。Cargo 离线索引缺 `serde`，Rust 未编译运行；脚本绑定 `127.0.0.1:0` 报 EPERM，未进入 ego、无截图及浏览器音效证据。下文历史记录不代表上述新增用例通过。

## 隔离复现

仓库根执行，使用已缓存的 Cargo 依赖及 Node 22。不要指向已有 Runtime。`hq_runtime` 仅生成临时项目，不启动监听、模型或子进程；`approval.request`、`member.add`、`task.fail` 等仅作 Engine 造数，不代表 HTTP 对外开放。

```sh
mkdir -p target
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$(mktemp -d "$PWD/target/hq-qa.XXXXXX")"
export TMPDIR="$HOME" TANGO_HOME="$HOME/tango" TANGO_SWARM_HOME="$HOME/runtime"
mkdir -p "$TANGO_HOME"
cargo test --offline --locked -p tango-swarm --test dashboard hq_runtime
cargo test --offline --locked -p tango-swarm --bin tango-swarm-runtime swarm_tui
cargo test --offline --locked -p tango-swarm --lib -- task_retry human_takeover owner_pause
node --test crates/tango-swarm/tests/*.test.mjs
```

本次通过：E 2、R 9 + 6、J 28。断线只覆盖前端拒绝派发、提交后丢响应不自动重放；演示只覆盖项目操作与 Owner 参数拒绝，不等于已证明全页面零请求。

## 浏览器与传输层（待验证）

当前沙箱拒绝监听 `127.0.0.1`（EPERM）；ego-browser 无法连接 bootstrap；Playwright 启动独立 Chrome 时 SingletonSocket bind 被拒。`hq-browser.mjs` 仅通过 `node --check`，**未生成截图**。在允许本地监听及独立 Chrome 配置的隔离测试机，沿用上方环境，预装 Playwright 和 Chrome，选空闲端口：

```sh
cargo test --offline --locked -p tango-swarm --test dashboard dashboard_requires_token
cargo build --offline --locked -p tango-swarm --bin tango-swarm-runtime
printf '%s\n' '{"swarm":{"dashboardPort":17868}}' > "$TANGO_HOME/config.json"
target/debug/tango-swarm-runtime serve --root "$TANGO_SWARM_HOME" &
qa_pid=$!
# 仅在该临时实例成功启动并监听后执行；不使用任何已有服务。
CHROME_CHANNEL=chrome node crates/tango-swarm/tests/hq-browser.mjs 17868 "$HOME/shots"
kill "$qa_pid"
```

预期输出（非本次证据）：`$HOME/shots/management-desktop.png`（1440×900）、`management-mobile.png`、`pause-confirm-mobile.png`（390×844）。核对中文标题、金额、原因输入、按钮无横向裁切，演示按 C 不开面板且 RPC 次数为零。该脚本拦截 RPC，仅用于布局、导航与故障注入；还需在独立临时实例用真实认证会话从 `/hq` 按表复测，双窗口竞争同一审批，断线重连核对状态和审计，不能以布局截图替代。
