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

## 浏览器与传输层：交协调员在沙箱外执行（未实测）

基线 `a561ccff`。此前沙箱记录为回环监听 EPERM、ego bootstrap 不可达。本次仅验证 Node 逻辑，**没有启动监听、浏览器或 Worker，没有实测 FPS、截图或 UI 通过结论**。旧 `hq-browser.mjs` 拦截 RPC，`hq-art-shots.mjs` 也不是本流程；不要运行它们。只在无个人数据的独立测试机/账号执行，需 Node 22、Git（含 `94321f10`）、lsof、可用 WebGL、已运行默认 bootstrap 的 ego-browser 及已缓存的构建依赖。不要导入浏览器配置、连接已有 Runtime 或向脚本传参。在仓库根执行：

```sh
node --test crates/tango-swarm/tests/hq-ego.test.mjs
# 沿用上方临时构建环境；确保二进制来自本次工作树
cargo build --offline --locked --target-dir target -p tango-swarm --bin tango-swarm-runtime
node crates/tango-swarm/tests/hq-ego.mjs
```

脚本在 `/tmp/hq-ego-*` 下独立创建 HOME、项目、配置和 Runtime，子进程只接收白名单环境。回环动态端口先由 OS 分配；释放后若被抢占则失败，不接管。先核对新子进程 PID、lsof 监听者、临时根内的 `runtime.json` 与 socket，再验证未授权 401、Bearer `runtime.status` 的 PID/runtimeId、空项目集。仅用本次生成的 `auth.token`，由 HQ 自己读取 sessionStorage 并发原认证请求，不访问 Dashboard 页面、不改白名单、不直接访问数据库。正常退出或断言失败时终止自己的 serve 子进程并删除临时 Runtime、项目和配置。

**结果通道**：ego-browser 0.6.5.39 可将 `HQ_RESULT:` 写在 stderr 的 notice 之后，stdout 为空。每轮只执行一次，分别收齐两流的分片后按行解析，仅接受退出码为 0 且两流合计恰好一行以 `HQ_RESULT:` 开头的有效结果。缺失、重复或解析失败报 `ego invalid result`，不回显原始输出，也不重试。回归测试使用本地 Node 子进程模拟 CLI，不启动浏览器或 Runtime。

**ego 连接与排错**：先用 `ego-browser nodejs` 做 15 秒无页面预检，仅打印固定标记。若出现 `[preflight] ego exit 5`，检查测试机默认 bootstrap 是否已就绪；此时尚未启动 Runtime。旧版随机指定服务名会连不到 bootstrap，不能再加该参数。只有 ego CLI 使用系统 HOME、PATH 等必要环境，Runtime 仍使用临时 HOME。每轮限时 180 秒，全部通过才另起 finish 轮。

**页面归属**：协调员实测 `14195e3d` 在 ego-browser 0.6.5.39 预检通过，但 create 在导航前报 `ownership AssertionError`：`task.page('p1')` 和 `info()` 不提供归属字段。修订后每轮只读本次随机名新建的唯一 TaskSpace 的 `await task.tabs()`，不枚举其他空间或全局页面。必须恰有一行，`label === 'p1'`、`openedBy === 'agent'` 且 `targetId` 为非空白字符串。create 返回的目标 ID 仅在内存传给后续各轮，不写报告；缺失、变化、多页或未知归属均停止。续轮还以 `page.url()` 核对隔离来源和 HQ 路径。诊断前重新核验该行；finish 仅在确认本次 Runtime 的 `/hq/demo` 并再次核对目标后清理。修订仅做模拟回归，真实导航及后续验收仍待外部执行。

失败即停，不重试、不切服务。记录终端阶段、退出码或错误类别；若脚本内失败且同一 p1 仍在隔离 HQ，原轮只补采打开的对话框和 canvas 数量，不输出页面正文、原始异常或 CLI 日志。CLI 中断或归属不明时无页面诊断。失败空间留在测试机，勿附着其他页面；销毁测试环境时一并清除。

### 独立长帧对照（协调员可选，不替代验收）

沿用上述隔离测试机、默认 bootstrap 和本工作树构建，单独运行，保持页面前台：

```sh
node --test crates/tango-swarm/tests/hq-{art,profile}.test.mjs
node crates/tango-swarm/tests/hq-profile-ego.mjs
```

第二条另建临时 Runtime 和专属 TaskSpace，依次采集空白页、32 人桌面、移动、真实 32 条消息突发，核对审计后输出 `/tmp/hq-profile-*/profile.json`。比较 `summary` 各组的 RAF 时间戳间隔 `raf`、回调到达间隔 `callbacks`、同步 `scene.render` 耗时 `render`（含阻塞，不是 GPU 计时）和绘制结束间隔 `gaps`。直方图分界为 20/35/50/90/110 ms，等于界值进右桶。`slow` 将 ≥50 ms 间隔拆成绘制和绘制外时间，关联长任务（null 表示不支持）及 `changes` 中的缩放、尺寸和渲染目标创建；嵌套耗时不能相加。空白页也有约 100 ms 间隔且 HQ 慢帧主要耗在绘制外，才支持调度假设，不能仅凭 p95 定因。

诊断与正式验收使用相同的默认 bootstrap、环境白名单、无页面预检及双流单标记解析。每组单独一轮（各限 180 秒），仅空白组创建随机 TaskSpace，后续只按本次名恢复。读取地址前后均要求 `task.tabs()` 唯一 agent `p1` 且目标 ID 不变。仅首次新建时，若初始地址精确为 `chrome://new-tab-page/`，只执行一次 `page.goto('about:blank')` 并复核归属和地址，不读取新标签内容或注入脚本。初始地址除该值和 `about:blank` 外均拒绝。确认精确 `about:blank` 后才模拟设备，探测前再次核验；桌面从该空白页导航；后续依次核对本次 origin 的 `/hq/demo`、移动工位 `/hq/demo/agent/2` 和本次项目路径。原始采样独占写入隔离 Runtime 临时目录，轮间回包只传组别和目标 ID，不再把四组长数组塞进一条日志。突发后返回演示页，外层核验实例、32 条审计和采样，保存后才另起结束轮复核精确 `/hq/demo` 并 `finish({keep:[]})`。

排错只记录固定组别和白名单子阶段。例如“空白页 / 创建空间”在探针之前，“桌面 / 场景就绪”在引擎加载之后；“调用退出”“调用中断或超时”和“回包解析”分别检查 CLI、轮次时限和双流唯一完整标记。不要转发原始输出。失败不重试、不补关页面；结束轮失败时已保存的文件不代表整次成功。若报“空白页 / 初始化”且未创建空间，先检查生成代码：ego 0.6.5.39 的 nodejs 环境会在 `await (async function …)` 处失败，即使原生 Node 模拟通过。每轮先绑定 `run`（profile）、`checkTab` 和 `probe`，再 `await run(...)`，文件模块用 `io` 避免与 `fs` 同名。生成代码回归覆盖采集和结束轮，不替代隔离机实测。

尺寸连续变化时直接画，稳定后才分配静态目标；大房间冻结材质就绪状态，仍逐帧绘制动态物体。`counts.captures/restores/effects` 分别统计整个引擎的 `bindFramebuffer/drawArraysType/enableEffect` 调用，不代表缓存命中或实际材质切换。用 `traces` 对照起止 scale、重建时间与突发 `latencyMs`；正式 FPS 仍用原验收脚本。

### 证据判读

- 以终端打印的 `evidence` 目录为准。`report.json` 逐阶段写入，须退出码 0 且 `complete: true`；残缺报告只作排错。`created.png` 只证明运行态。每次状态检查另经本实例认证 IPC 只读 `worker.list`（不在 HTTP 白名单），要求非空且所有 processId 为空，同时 `activeProcesses=0`。无执行器、模型、密钥配置；不把运行态、成员或消息回执当成 Worker 执行。
- `/hq` 大厅 → 总裁室 → 新建调研项目，预览、明确 guarded/¥10、二次确认，390×844 触摸暂停、恢复、预算 ¥15；办公室会议桌向两位成员发送 Owner 会议并看回执，审批桌分别批准/拒绝无执行内容的 `qa` 申请，取消后活动大屏查看原始事件。独立认证 RPC 回读状态、审批 ID/理由/决定人和严格项目审计，检查单次写入。报告 `transitions` 记录暂停来源（必须为 `dashboard` HTTP 传输，不是跳转页面）、预算前后值、会议收件人和两条审批决定。`phases.owner.selected` 是提交前 UI 实际勾选的两位成员，必须和审计参会人、`message.list` 的两条同线程同正文回执逐一对应；`receipts` 只记录消息 ID、收件人和 `queued`，不代表已读。申请造数和独立压力项目走真实 HTTP，不替代被测 UI。检查 `pause-confirm-mobile.png`、`owner.png`、`audit.png` 的中文、金额与按钮可见性。
- 真实 `/hq/demo` 七档 1/3/6/8/12/16/32，检查人物、工位、屏幕数量及位置，反复 1↔32 检查旧场景 disposed、单场景和网格/材质/纹理/缓存计数；不等于 GPU 显存已回收。用真实页面 Resource Timing 中已知非零的 `/api/rpc` 作阳性对照，演示页检查整页已完成请求为零，覆盖至少两轮 3 秒刷新。`mobile-32.png` 对应 390×844、CDP 真实 touch 序列、可信 touch 指针、按住前进后验证相机移动、触摸地图传送；非实体手机实测。
- `demo-32.png`、`mobile-32.png` 对应 32 人演示渲染；另建 32 名未启动成员的压力项目，`burst.png` 对应活动大屏打开时并发 32 条真实 Owner 消息，记录至所有消息 ID 出现在原始事件的 `latencyMs` 并按 `phases.burst.messages` 中的 32 个不同 ID 逐条核对项目、Owner 和目标成员。三组均用 Babylon 渲染后回调采样 ≥6.5 秒（突发组至少覆盖最后一条消息可见后的下一帧），报告帧间隔数、耗时、平均 FPS、p95/最大帧间隔和起止缩放。请附测试机 GPU、系统和 ego 版本；不以逻辑测试或刷新率代替实测。
- 32 人性能回归：演示页没有活动轮询，因此三组共有的长帧不能只归因于 RPC。`hq-art.test.mjs` 使用离线 Babylon 检查 16 人以上房间的静态漫反射顶点烘焙、候选网格缓存及视角/姿态失效、小道具细分和离屏纹理合并；场景仍逐帧绘制。复测时另看墙面、地板亮度、转身后屏幕更新和走近工位的动画。`hq-activity.test.mjs` 检查实时页单次增量插入 32 条时保留旧节点，成功后 1 秒再查、失败后 3 秒重试。以上计数不代表 GPU 耗时或达到 28 FPS。
- 以 `580f4128` 为基线，活动大屏正面视角、32 人全部打字时，离线 Babylon 测试在整座剔除前仍选入背后的 775 个角色部件和信号，剔除后为 0；转回工位必须重新选入完整角色。另一个静止视角中候选由 252 降到 104，其中不透明层命中时可免提交 45 个网格、140071 个顶点。数字只对应测试布局，不是线上绘制调用数。WebGL 2 色深复用的单测模拟帧缓冲，需协调员另用原脚本验证真实着色器、缩放后遮挡、玻璃、屏幕文字、转身及人物切换，核对 32 条原始事件可滚动查看；报告三组 FPS、p95、最大帧间隔及消息时延。
- 仅对比图的 before 使用另一随机回环端口只读提供 `git show 94321f10` 的演示静态资源；after 使用当前 Runtime 的 `/hq/demo`。三人、1440×900、倍率 1、相同相机坐标，人工并排检查 `before/after-aisle.png`、`before/after-desk.png` 的光照、遮挡和可读性。双窗口审批竞争、断线重连、实体机与全部 TUI 细项尚不在这条自动链路内。
