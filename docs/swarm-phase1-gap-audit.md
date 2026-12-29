# Phase 1 Swarm 规格 ↔ 实现缺口审计

> 本文保留历史基线与后续修复过程。最新跨平台测试、编译返工、独立审核和 SSH 故障转移证据见 [2026-12-27 三阶段验收记录](swarm-roadmap-acceptance.md)。

日期：2026-12-26 · 审计基线：`tango/swarm-m0` @ `d30f2a1c`（`681067db` 之上仅测试加固）
范围：`docs/superpowers/specs/swarm/009–041` 的验收场景与 Phase 1 M0–M4。

## 方法与证据

- 只读审阅全部规格、`crates/tango-swarm/src` 与 `crates/tango-swarm/tests/support/*.rs`。
- 实际运行证据（2026-12-26）：
  - macOS 本机：`cargo test -p tango-swarm --no-fail-fast` EXIT=0，52 个测试套件全绿；`cargo test -p tango-guard` 20 passed；`tango-guard docs-check` ok。
  - Linux VM（`office4090.nvpn` / `tango-linux`，Ubuntu 22.04）：完整 `cargo test -p tango-swarm --no-fail-fast` `LX_EXIT=0`，52 个套件全绿（含 bwrap 沙箱与 approval e2e）。
  - Windows VM（`office4090.nvpn` / `192.168.122.173`，Windows Server）：完整 `cargo test -p tango-swarm --no-fail-fast` 全绿；`cli` 7/7、`model_proxy_runtime` 4/4、`drill` 1/1、`worker_supervision` 适用项通过；随后受影响的 `cooperative_pause` 6/6、`engine` 12/12 复跑通过。
  - 远端 GitHub Actions 三平台矩阵（`.github/workflows/ci.yml` 的 `swarm-runtime` job）尚未执行：分支按约定未 push/merge，因此**没有远端 CI 证据**。

图例：**covered** = 行为与测试均有；**partial** = 行为存在但字段/约束/测试不足；**missing** = 行为缺失。

## 规格逐条映射

### 009 · 任务派工

- 前置未完成不派工 — covered：`collab.rs` `task_ready` + `collaboration.rs::dependency_dispatch_lease_fencing_and_attempt_limits`。
- 最擅长成员无目录授权时改选、不得自动扩权 — partial：调度器只按空闲/能力/预算筛选（`collab.rs:2980-2994`）；任务无 required-dir/tool 字段，目录授权不参与派工；无合格能力的 infeasible 路径有测试（`budget_stall.rs::infeasible_capabilities_and_heartbeat_live_stalls_are_reported_and_escalated`）。
- 两成员竞争同一任务只有一个负责人 — partial：单写者事务 + `task_leases_one_active` 唯一索引；无并发竞争测试。

### 010 · 进度与交付物

- 重启后从持久化事件恢复任务状态 — covered：`recovery.rs::expired_lease_is_recovered_with_new_attempt_and_fencing_token`、`drill.rs::crash_recovery_and_restore_drill_preserves_delivery_and_backups`。
- 重复事件不重复完成/集成 — partial：旧租约拒绝（`validate_lease`）、集成队列幂等；无重复 `task.complete`/重复 `deliverable.add` 测试，`deliverable.add` 无幂等键。
- 无交付物/证据不能自动验收 — covered：`collab.rs:3960-3982`、`collaboration.rs`（无 deliverable 拒绝）。
- blocked 事件可见并支持改派/上下文/用户决策 — covered：`proposals.rs`、`arbitration.rs`。

### 011 · 分级自愈与恢复

- 上游临时错误有限重试，重复超时停止并报告 — partial：HTTP 429/503 有限重试有测试（`broker_proxy.rs::broker_rate_limit_retries_are_bounded_and_audited`）；超时/连接错误直接失败（`engine.rs:3303-3323`），无重试测试。
- 编译/测试失败不得当网络错误重试 — partial：失败入 `task_attempts` 并 rework（`collaboration.rs`、`attempts.rs`），但无故障分类/诊断子系统，仅因 broker 重试只覆盖 429/503。
- Worker 消失后依据事件/租约恢复，绝不双活租约 — covered（租约/围栏）：`recovery.rs`、`concurrency_faults.rs`、`takeover.rs`、`supervisor.rs`、`drill.rs`；租约到期到 attempts 耗尽后暂停无测试。
- 自愈不得绕过预算/权限/审批 — covered（代码），缺专门 recovery 路径测试。

### 012 · 硬预算与运行资源限制

- 单任务预算耗尽不得继续消耗 — covered：`budget_stall.rs::task_hard_budget_caps_cost_pauses_lease_and_resumes_after_adjustment`。
- 团队总预算耗尽不得通过新成员/新任务/重试绕过 — partial：`collab.rs:2784-2790, 9407-9412` 有拦截；缺该场景测试（`governance.rs` 只测成员上限与 setBudget 边界）。
- 降低并发上限后不超发 — covered：`resource_limits.rs::runtime_concurrency_can_be_lowered_and_raised_with_pressure_and_queue_evidence`、`::per_swarm_concurrency_can_be_adjusted_without_killing_active_leases`。
- 提高授权额度后暂停任务恢复调度 — partial：任务级有测试并恢复；团队级 `swarm.setBudget`（`collab.rs:5450-5510`）不调用 `schedule_swarm`，默认 `globalMaxConcurrency=0` 时不会重新派工。
- 额度变更记录操作者/时间/前后值/原因 — partial：`task.budget_changed` 有 `changedBy`；`swarm.budget_changed`（`collab.rs:5500-5508`）缺操作者；事件 actor 固定 `runtime`。

### 013 · 可观测性与审计

- 离线期间事件重连后按游标追赶 — covered：`engine.rs` 多个订阅重放/并发/滞后测试。
- 按 Swarm/任务/成员/时间/类型查询历史 — covered：`audit.rs::audit_query_filters_and_export_cover_swarm_task_member_time_and_kind`。
- 权限/预算/计划/派工/审批/集成变更可追溯来源与原因 — partial：事件齐全，但 `Actor` 只有 `runtime()`（`events.rs:16-23`），部分 payload 缺操作者/原因（如 `swarm.budget_changed`）。
- 重复事件不重复状态转换，日志缺口显式报错并可恢复 — covered：`engine.rs::slow_subscriber_is_cut_off_with_lag_and_can_resume_from_cursor` 等 + TUI 按 seq 去重。
- 审计隔离/不暴露凭据/正文与索引分离/导出过滤 — partial：`secrets_broker.rs`、`audit.rs` 覆盖脱敏与导出过滤；本地单 token 全权模型，无多用户权限隔离。

### 014 · 结构化 Agent 消息协议

- 接口决策请求/回复与关联链路可查 — covered：`messaging.rs::structured_messages_track_delivery_decisions_correlation_and_expiry`。
- 重复投递无重复副作用；状态区分 received/processed/rejected/expired — covered：同上。
- 消息共享契约不得扩权 — covered（代码）；无“消息内嵌授权指令无效”的直接测试。
- 离线成员消息持久排队；过期/撤销恢复后不误执行 — partial：`messaging.rs` 覆盖排队/过期/撤销，但无 Runtime 重启后的持久性测试。
- 消息字段、正文/索引分离、大 payload 引用 — partial：表结构与 JSON payload 存在；无 artifact/context 引用校验或大小测试。
- 消息不改变状态；提议经 Runtime 校验提交 — covered：`proposals.rs`。
- 敏感消息遵循成员认证与 Swarm 隔离 — partial：`message_context`/`agent.call` 强制身份；`message.list` 无按成员读取授权（本地单用户信任模型）。

### 015 · 统一 CLI/TUI/Agent 控制面

- CLI 创建 Swarm 可在 TUI 观察控制，反向可见 — partial：`cli.rs::cli_swarm_control_workflow`、`::cli_approvals_events_and_tui_snapshot_expose_control_surface`；TUI 无创建命令，反向路径无直接测试。
- 未授权 Agent tool 调用被拒并审计 — covered：`agent_tools.rs::member_sessions_scope_agent_tools_and_audit_denials`。
- TUI 断开不停止 Swarm，重连恢复追赶 — partial：Runtime 订阅重放有测试，TUI 断线重连无显式测试。
- 人类与 Agent 并发控制经 Runtime 一致性检查 — partial：单写者 Engine + `BEGIN IMMEDIATE`；无显式并发控制测试。
- CLI/TUI/Agent 功能与协议预留 — partial：CLI/TUI/Agent tools 有；ACP 仅协议版本预留，无 Swarm ACP 适配器。

### 016 · 目标与验收标准

- 模糊目标需澄清，不得自行达标 — partial：`swarm.define` 返回 warning + missingConfirmations（`creation.rs::define_previews_without_creating_and_requires_explicit_confirmations`），但非阻断。
- Worker 全完成但缺集成验证仍不能成功 — covered：`check_swarm_completion` + `acceptance_version.rs`、`delegation.rs`、`acceptance_e2e.rs`。
- 验收可追溯到产物版本，旧版本通过不证明新版本 — covered：`acceptance_version.rs::task_linked_acceptance_evidence_is_invalidated_by_new_versions_and_rework`。
- 用户确认标准不得由 Agent 自评 — covered：`acceptance_version.rs::acceptance_requires_current_artifact_and_user_only_confirmation`。

### 017 · 分层质量保证

- 低风险文案改动至少 L1 验证且不启动完整团队 — partial：低风险直接完成有测试（`delivery.rs`）；但 L1 编译/测试证据未强制，`complete_task` 只要求 ≥1 deliverable。
- 高风险认证/支付/迁移触发 L2–L4 独立成员/模型 — partial：仅 low vs 非 low 二值门槛（`collab.rs:4005`），高风险不强制 L3/L4。
- 实现者自报不能满足 L2，同一 Agent 不能兼实现者/Evaluator — covered（L2/L4）：`collaboration.rs`、`acceptance_version.rs`；`task.review` 不校验 reviewer 角色/能力，implementer 可做 L2 审查。
- 集成测试失败退回修复并保留证据 — covered（合并冲突）：`delivery.rs::integration_conflict_returns_task_to_rework_and_keeps_first_merge`；非合并型验证任务失败退回无直接测试。

### 018 · 尝试次数上限

- 任务较低上限即使团队额度有余也停止 — covered：`attempts.rs::attempt_caps_can_only_be_raised_by_users_and_history_is_preserved`。
- 网络错误后换模型仍计入任务上限 — partial：计数在 `tasks.attempt`（`collab.rs:3071,4106`），无换模型测试。
- 并发自愈争最后一次额度最多一个租约 — partial：单写者 + 唯一索引，无并发测试。
- 提高上限后恢复且历史不清零 — covered：`attempts.rs`。
- 尝试记录含编号/原因/执行者/预算消耗/输入版本/结果/证据 — partial：`task_attempts` 缺 per-attempt 预算消耗与输入交付物版本。

### 019 · 暂停与接管

- 暂停受理后排队任务不启动 — covered：`cooperative_pause.rs`、`collaboration.rs::pause_revokes_leases_resume_dispatches_new_fencing_token`。
- 写入中暂停到安全点并保存进度，确认前不显示 paused — covered（Unix）：`cooperative_pause.rs`、`worker_supervision.rs`；独立 `worker run` 的 writer 树测试多为 `#[cfg(unix)]`，Windows 覆盖弱。
- 超时隔离/终止且不把 worktree 交另一写者 — covered：`engine.rs:2214`、`cooperative_pause.rs`、`worker_supervision.rs`。
- 接管有租约转移事件，旧 Worker 失去写权 — covered：`takeover.rs::task_takeover_transfers_lease_with_fencing_and_blocks_stale_writer`、`handoff_gate.rs`。
- 暂停恢复后已完成不重复、未完成重新校验 — partial：`collaboration.rs` 覆盖未完成新 token；无“已完成任务暂停恢复不重派”断言。

### 020 · 持久化

- 任务与事件同事务提交/回滚 — covered：`store_events.rs::failed_business_transaction_leaves_no_event_and_sequence_usable`。
- 对象写入与元数据提交间崩溃无半引用，孤儿可清理 — covered：`objects.rs`。
- 多客户端并发读写不超发租约/预算 — partial：单写者 Engine + `BEGIN IMMEDIATE`；仅 broker 幂等有并发测试，无租约/预算并发测试。
- SQLite 不可用/迁移失败停止写并提供诊断路径 — partial：启动损坏/迁移失败测试齐全；运行中 SQLite 失效无测试。
- 摘要检测交付物损坏；不覆盖 Session JSONL/Git history — covered：`objects.rs`、`delivery.rs`、`drill.rs`。

### 021 · 跨平台原生 IPC

- 同一协议契约在三平台 IPC 通过 — covered：`ipc_contract.rs` + CI 三平台矩阵；实际 macOS/Linux VM/Windows VM 全量通过；041 §12 的 `--features platform-tests` 在 Cargo.toml 中不存在（命令不兼容）。
- 多客户端连接；重启后按游标追赶 — partial：订阅重放/滞后测试齐全；缺“跨 Runtime 重启按 lastDeliveredSeq 追赶”测试。
- 未授权本地进程连接后不能调用敏感操作 — covered：`lifecycle.rs` 认证/握手/版本测试、`protocol.rs`。
- 取消/暂停/关闭清理进程树 — covered（原语）：`supervisor.rs` Unix+Windows Job Object、`cli.rs`；独立 worker writer 场景 Windows 覆盖弱。
- 路径/权限/锁覆盖平台差异，不以 Unix 保证 Windows 安全 — partial：`ipc_contract.rs` Windows ACL 正测；objects/backups/auth.token 无 Windows ACL 断言，部分 Unix-only 权限负测。

### 022 · 团队模板

- 市场分析类目标匹配研究/分析团队而非开发团队 — missing：`templates.rs` 仅内置 `software-delivery`；`templates.rs` 明确断言 `templateId:"auto"` 对非软件目标 InvalidRequest。注：Phase 2 边界把非编码团队列为后续阶段，但 022 验收场景已提前要求。
- 无 Git 调研/文档/运营任务可建队执行验证交付 — missing/partial：仅软件模板 DAG；用户模板可声明角色但无非代码端到端场景。
- 自动选择与调整可追溯版本/原因，用户可覆盖 — partial：`template.applied` 含 id/version/source/roles/memberIds，无选择原因/分数/参数覆盖记录；override 有测试（`templates.rs::software_template_catalog_selects_roles_plan_and_respects_overrides`）。
- 模板不得扩权 — covered：`templates.rs::user_and_project_template_catalogs_override_and_reject_permission_expansion`。
- 导出保存前排除凭据/私有会话/敏感数据 — missing：无模板 export/import API/CLI。
- 模板字段（preferred model、communication rules、quality gates、tool/skill、role prompt、decomposition strategy） — partial/missing：`TeamTemplate` 未建模。

### 023 · 角色与能力授权

- 模板要求写目录/MCP 但用户未授权不授予 — partial：声明式文件权限被剥离有测试（`creation.rs`）；无模板 requirements→grants 合并。
- 必需模型/工具不可用返回 infeasible，不降级高权限替代 — partial：缺失能力 infeasible 有测试；模型/工具可用性路径缺失。
- 可选云端 MCP 未获准可在本地合规改派 — partial：secret host allowlist 与 model/broker 拒绝有测试；无 MCP 能力原语/本地改派。
- 运行中批准新增能力有事件且仅授予指定成员范围 — covered：`capability_grants.rs::member_grants_are_auditable_and_revocation_fences_active_leases`。
- Attached Session 权限不自动成为 Swarm 权限 — missing：schema 有 `attached` 枚举，无 attach/delegation RPC 或测试。

### 024 · 交接包

- Worker 崩溃后新成员从完整版本继续并看到失败证据 — partial：handoff 生成含 attempts/evidence/validation，无 crash→handoff→新成员端到端测试。
- 新 Worker 未确认不转租约/不开写权 — covered：`handoff_gate.rs::handoff_packages_are_structured_versioned_and_gate_takeover_until_latest_ack`。
- 交接期间旧 Worker 不能写同一 worktree，接收前保持可恢复 — covered：`takeover.rs`、`cooperative_pause.rs`、`handoff_gate.rs`。
- 新版本可查、审计、任务/交付物引用一致 — covered/partial：`handoff_gate.rs` 版本/旧 ack 冲突/事件；deliverable 无显式版本号。
- 不含无关私聊/私有推理，不自动扩权 — partial：runtime 生成部分无权限字段；调用方传入 `package` 原样存储（`collab.rs:8951-8955,9200`），无过滤测试。

### 025 · Action Ledger

- 崩溃后接手者看到 action ID 与 `unknown`，核实前不重发 — **missing（runtime 路径）**：`action.update` 可手动置 `unknown`（`collaboration.rs:724-739`），但 broker/model 超时直接置 `failed`（`engine.rs:2024,2114`），且无重启时 `dispatched`→`unknown` 对账。
- 幂等 API 重试沿用稳定 key 并记录尝试/证据 — covered（本地）：`broker_proxy.rs` 并发/重启重放、`model_proxy_runtime.rs`；外部 HTTP 未转发 provider idempotency header（`broker.rs:152-163`）。
- 可补偿操作产生关联补偿 action，原操作留审计 — **missing**：`compensation_for` 列存在但无写入路径、无 `compensationFor` 入参、无测试。
- 高风险付款/删除不能绕过硬审批 — covered：`governance.rs`、`model_proxy_runtime.rs`、`collab.rs:8778-8790`。
- Ledger/日志不含凭据/敏感输入，授权者可定位安全引用 — covered：`broker_proxy.rs`、`secrets_broker.rs`、`model_proxy_runtime.rs`。
- 风险分类驱动授权/审批/重试/核实 — partial：risk 由调用方声明，无 Runtime 分类；`update_action` 状态转换无校验。

### 026 · 本地风险策略

- 普通系统用户可创建本地 Swarm — covered：`governance.rs` 等。
- 本机策略禁止外发邮件，即使团队有工具也拒绝并记录规则 — covered：`governance.rs::local_risk_policy_forbids_kinds_and_adds_approval_requirements`、`broker_proxy.rs`（未触网）。
- 基线逐次审批，autonomous 也必须等，批准一次不是后续授权 — covered（结构）：`governance.rs`、`broker_proxy.rs`、`model_proxy_runtime.rs`；无“批准 A 不授权 B”测试。
- 只授权团队 A 发信，团队 B 同模板不能获得 — partial/missing：无 per-Swarm action-kind 授权；仅 secret swarm 范围/成员网络能力/模板不带权限间接约束。
- 内置基线不可被配置放宽，禁止项不能靠一次批准绕过 — partial：仅 irreversible/high_risk 强制审批，无内置禁止列表/配置放宽测试。
- 模板/Coordinator/Worker 不能改阈值，Agent 不能代用户审批 — covered（代码）：`agent.call` 白名单排除 `approval.decide`/`action.begin`；无直接 `approval.decide` 拒绝测试。

### 027 · 归档与长期团队

- 完成 Swarm 自动归档 — covered：`archive_teams.rs::completed_swarm_archives_automatically_and_teams_reuse_without_permissions`。
- 清理过期临时文件前验证无活跃任务/引用/恢复点依赖 — partial：`archive.prune` 检查 state/lease；未检查 archive refs/restore points，`ObjectStore::gc` 未接入 prune，无 worktree/log/temp 清理。
- 提升长期团队复用角色经验但不带旧目录/MCP 权限 — partial：`archive_teams.rs` 验证权限/预算/secret 剥离；无 MCP 模型/测试。
- 删除团队档案按引用回收对象 — **missing**：`team.delete` 仅删 JSON（`archive.rs:484-493`）。
- 归档缺大对象明确降级，不把旧验证当当前验证 — covered：`archive_degradation.rs::archive_reports_degraded_integrity_when_referenced_objects_are_missing`。
- 保留决策/最终验收报告/证据索引/交付物 — partial：归档含 swarm/members/tasks/acceptance/deliverables/integration；缺 proposals/disputes/approvals/goal history/handoffs；无 archive restore-to-execution。
- 长期团队非常驻，新 Swarm 重新授权/预算，过期经验可标记复验 — partial：`team.apply` 空授权/零预算/freshAuthorizationRequired；无 stale-experience 标记。

### 028 · 团队复盘与证据优化

- 无对照/复现证据不推断新模型/分工更好 — covered：`team_learning.rs::retrospectives_feed_pinned_versioned_profiles_with_safe_rollback_and_isolation`。
- 自动优化记录版本指标，可查看 diff 并回滚 — covered：同上。
- 优化器不能突破云端/本地策略、预算、独立 Reviewer — partial：独立 Reviewer 保持有测试；无云端/本地模型策略配置可执行。
- 项目敏感产物不进入其他项目画像/全局经验 — covered：`team_learning.rs` 隔离 + `retro.export` metadataOnly。
- 固定版本时自动复盘只建议不应用 — covered：`team_learning.rs` pin/unpin。
- 版本不可变、仅影响后续运行、不静默改写运行中 Swarm — covered/partial：profile 版本/回滚测试；运行中 Swarm 拒绝换 profile 的守卫无直接测试。
- 数据不足/不可比标记不确定 — partial：证据充分性有；任务可比性检查无独立测试。

### 029 · Swarm of Swarms

- 多个长期团队并行接收子目标并汇报可验证交付物 — partial：单子 Swarm 委托测试 `delegation.rs`；`swarm.create` 无 teamId，不能以长期团队作为子团队，无多子并行测试。
- 递归硬深度被拒且不可绕过 — covered：`delegation.rs::delegation_rework_and_hard_depth_limit_and_deadline_sweep`。
- 预算切分后全局账本只记一次，父子视图可归属 — covered：`delegation.rs` 多测试。
- 子团队越权目录/MCP 被拒并上报 — partial：目录/能力委托有测试；secret_refs 未设置 swarm_id 时全局可按名寻址。
- 子验收通过但父集成/总验收失败，父未完成并可退回 — covered：`delegation.rs`。
- 父暂停阻止后代新任务，后代按统一安全暂停收敛 — covered：`delegation.rs`、`cooperative_pause.rs::descendant_writer_blocks_parent_pause_finalization_and_resume`。

### 030 · 多团队冲突仲裁

- 多数赞成不能覆盖已通过契约测试 — covered：`arbitration.rs::tiered_dispute_arbitration_blocks_only_related_work_and_preserves_history`。
- 协商失败由共同上级裁决；L4 看到脱敏证据而非私有对话 — partial：L2/L3/L4 与 reviewer 校验有；无脱敏/无私聊断言。
- 需要额外授权/超预算争议不能由 Coordinator 批准 — partial：permission 类别 L5 有测试；budget/scope 未测。
- 接口争议阻塞相关依赖，不影响无关任务 — partial：无关任务继续有测；依赖任务阻塞无场景测试。
- 用户决定保留证据理由，新证据追加复核不改历史 — covered：`arbitration.rs`。
- L1–L4 分级，L4 独立 Reviewer 非作者/实现者/直接受益者 — partial：仅排除争议方与 chosen claim 作者；无 implementer/beneficiary 检查。
- L5 覆盖 scope/permission/budget/不可逆/高风险/重大取舍 — partial：仅类别强制 L5；无“证据仍无法解决重大取舍”自动升级。
- 仲裁不能覆盖安全基线/权限拒绝/预算硬上限/质量门 — partial/missing：无联动与测试。

### 031 · 主动协作

- Backend 向关联任务成员分享契约，不广播无关成员 — partial：`proposals.rs` `share_context` 记 ledger；`create_proposal` 只写 coordinator 消息，无按 taskId/relatedTaskIds 路由投递。
- Tester 提议合并排查任务；任务创建/改图仍需 Coordinator + Runtime 校验 — partial：`propose_task` accept 经 `create_task`；无 `propose_split`/合并调查任务测试。
- 空闲成员申请支援繁忙团队，Runtime 满足依赖/能力/授权/并发/预算才调度 — partial：`request_help` 代码路径存在，无测试。
- 重复风险提示合并或按策略静音，不无限重复通知 — partial：mute/merge 去重有测；无用户可配静音策略/频率/通知预算。
- 提议新任务不能绕过硬预算/attempt cap/质量下限/人工审批 — partial：经 `create_task`/dispatch 校验；无对应拒绝测试。
- 可配置主动消息/推理预算，高风险安全报告即时高优先级 — partial/missing：`report_risk` priority/审计有测；`SwarmConfig` 无主动预算配置键，无独立高优通道。

### 032 · 目标版本化

- 运行中移除功能：未开始退出调度，执行中安全暂停，不影响其他 — partial：`goal_versioning.rs::goal_versioning_applies_impact_and_preserves_history` 中取消 active lease 是立即 revoke，不是协作安全暂停。
- 已通过测试后改需求：旧证据保留并标记不适用，受影响重新验证 — covered：`goal_versioning.rs`、`acceptance_version.rs`。
- 新目标超预算/需额外权限时暂停等待授权 — partial：预算暂停有测；权限变化检测/暂停缺失。
- 已发送通知/订单不消失，由 Action Ledger 核对同一 action — **missing**：`set_goal` 不读/写 `action_ledger`，无测试。
- 影响报告/版本 diff 可查，历史不改写 — covered：`goal_versioning.rs`。

### 033 · 统一创建入口

- `/swarm <goal>` 生成等价待确认定义 — partial：CLI `swarm define/create/wizard` 有；TUI 无 `/swarm` slash command；三入口等价无断言。
- 自然语言目标列推荐配置，用户选择自主权/预算 — partial：`swarm.define` 返回 missingConfirmations；但 `swarm.create` 省略时静默默认 `autonomy=guarded`/`budgetCny=100`（`collab.rs:932,982`）。
- 配置声称工具/目录权限不直接生效 — covered：`creation.rs::declarative_file_creation_matches_runtime_validation_and_strips_permissions`。
- 三入口最终定义与事件流程一致 — partial：`creationSource` 记录与分别测试；无跨入口等价测试。

### 034 · Swarm 控制中心 Dashboard

- 同一 Web Dashboard 浏览器与 Tauri 壳可用 — covered/partial：`dashboard.rs` HTTP/embed + `desktop/src-tauri` 单测；无 Tauri e2e。
- 定位阻塞任务与审批请求，普通聊天界面快速看总状态 — partial：Dashboard Tasks 阻塞徽标/Approvals；主 TUI 聊天无 Swarm 状态摘要。
- 打开成员/任务记录不越权，所有人工操作进审计 — partial：Dashboard 只有表格+审批/暂停/创建，无成员/任务详情、对话、接管、预算/并发调整；测试未断言 Dashboard 操作审计行。
- 未授权网页/跨站不能调用控制 API — covered：`dashboard.rs::dashboard_requires_token_rejects_cross_origin_and_proxies_engine_rpc`。
- UI 非第二状态权威，重启/刷新可重建 — covered（设计）/弱测试：仅 RPC/事件轮询，无重启刷新浏览器测试。
- 七视图（Teams 层级、Tasks 依赖图/阻塞链/关键路径、Activity 实时事件/通信/决策/交接等） — partial：七标签存在，但 Teams/Tasks 为平表，无依赖图/关键路径，Activity 仅审计事件。
- UI 改动需浏览器/截图验证 — missing：仅 raw HTTP 测试，无浏览器测试/截图。

### 035 · 沙箱与秘密

- 任意编译/脚本/工具无法读写未授权成员 worktree — covered：`sandbox_isolation.rs` macOS/Linux + Windows AppContainer 测试。
- Worker 拿不到长期 API key — covered：`sandbox_isolation.rs`、`secrets_broker.rs`、`worker_e2e.rs`。
- 未获准外网请求被拒；经代理留下目标/授权/结果 — covered（代理）；沙箱网络拒绝仅 Windows 有测试（`windows_appcontainer_denies_loopback_network_and_outside_writes`），macOS/Linux 无出站网络断言。
- 恶意网页/文件不能使 Worker 自行扩权/取令牌 — partial：间接结构覆盖（agent.call 白名单、broker allowlist、租约）；无沙箱内 Worker 尝试连接 Runtime IPC/自建 session/扩 host 的对抗测试。
- 沙箱不可用平台报告限制并拒绝高风险 — covered（代码）/缺测试：`sandbox.status` degradedReasons；无强制不可用并断言拒绝的测试。

### 036 · Worker 租约与心跳

- 两并发重启/改派请求仅一个获租约/token — partial：单写者 + 唯一索引 + takeover 查活跃租约；无并发测试。
- 心跳恢复但租约已转移时写/副作用被拒，用交接包继续 — partial：`takeover.rs`、`handoff_gate.rs`、`broker_proxy.rs::broker_request_task_calls_require_active_lease`；无 heartbeat 重连测试。
- 暂停后不发新租约，现有安全点释放或撤销 — covered：`cooperative_pause.rs`、`collaboration.rs`。
- 强制终止只清理受管进程树，不误杀其他任务，保留日志/工作区 — partial：`supervisor.rs` 两平台树终止/不误杀；无兄弟任务存活测试。
- 心跳在但长期无阶段事件 → 停滞检测/升级，不伪造进度 — covered：`budget_stall.rs::infeasible_capabilities_and_heartbeat_live_stalls_are_reported_and_escalated`。
- 续租校验任务/成员/预算/授权/暂停 — partial：`validate_lease` 覆盖状态/令牌/过期/暂停/assignee；未检查成员预算（授权撤销有 lease revoke）。
- 进程退出/心跳丢失/租约到期分事件 — partial：`lease.expired`、`process.*` 有；`last_heartbeat_ms` 仅存储/报告，无心跳丢失超时事件。

### 037 · Runtime 升级与兼容

- 无任务时替换发行版，下次唤醒/空闲采用新版本 — **missing**：仅显式 `upgrade prepare`（`main.rs:753-778`）要求空闲，无 idle grace 自动采用。
- 长任务升级不偷杀 Worker；先停派工、安全点收敛、持久化、再原子切换 — **missing/partial**：`runtime.prepareUpgrade` 有活跃操作/进程直接 BUSY（`engine.rs:1229-1245`），无停派工/收敛/checkpoint/二进制切换。
- 迁移/启动失败可从升级前快照恢复并重跑旧版 — partial：迁移失败回滚有测（`upgrade.rs`）；成功迁移后启动失败无恢复路径/测试（`upgrade.rs:436-438` 清 state）。
- 旧 Worker 切换后续租/写入被拒，新 Worker 新租约继续 — partial/missing：无 upgrade epoch/旧租约失效；仅通用 fencing 测试。
- 旧客户端获得明确协议版本错误/兼容提示 — covered：`lifecycle.rs`、`protocol.rs`、`upgrade.rs::incompatible_protocol_refuses_boot_without_touching_database`。
- 升级前完整性快照；事务迁移；客户端按游标追赶；任务恢复前校验工作区 — partial：快照/事务迁移/游标有；无工作区恢复校验。

### 038 · 备份、恢复与灾难恢复

- 从最近有效增量备份重建 Shadow Runtime，恢复任务/成员/事件/对象引用并查询历史 — partial：`restore.rs::shadow_restore_is_verified_and_leaves_live_untouched`、`::activate_replaces_live_and_new_runtime_reads_backup_state`；备份为完整 SQLite 快照 + 对象 CAS 去重（非增量 DB）；测试未断言任务/成员/对象引用恢复。
- 损坏对象或缺失 Git commit 明确检测，Shadow 失败且不替换 live — partial：对象损坏/DB 损坏/too-new schema 有；**backup/restore 完全无 Git refs/commit 校验**（`backup.rs:333-410`、`restore.rs:364-423,469-532`），无缺失 commit shadow 测试。
- 备份不影响活跃 Runtime 一致性 — covered/弱：在线 backup API + `backup_runs_during_concurrent_writes`（直连 Store，非 live server）。
- 备份无原始 API key/密码；恢复后 Secret Broker 引用仍可访问 — partial：secrets 仅引用（`secrets.rs`），`secrets_broker.rs` 证明不落 SQLite/审计；无 backup 字节扫描测试、无 restore 后 broker 可用测试。
- 保留期清理只删无引用/过期旧备份，至少留一个已验证恢复点；损坏对象显式报告 — partial：`backup.rs::prune_keeps_newest_n_never_last_and_gcs_shared_objects`；`_now_ms` 未使用（无过期策略），损坏备份不报告。
- 备份范围含 Git refs/checkpoint/工作区元数据，不含凭据 — **missing Git/workspace**：manifest 仅 DB snapshot + objects（`backup.rs:171-184,333-347`）。
- 恢复校验 DB/对象/任务图/租约/授权引用/Git 依赖，失败不动原数据，验证后用户切换 — partial：DB/对象/schema/激活失败回滚有；任务图/租约/授权引用/Git 依赖未校验。

### 039 · 资源调度

- 多 Swarm 并发在配置容量内，其余排队 — partial：租约级全局/Swarm 并发（`scheduling.rs`、`resource_limits.rs`）；无 CPU/RAM/GPU/本地模型/provider 容量账本。
- 大团队占满配额时小团队仍公平调度 — covered：`scheduling.rs::global_capacity_queues_tasks_and_fair_scheduler_serves_smaller_swarm`。
- 交互会话资源紧张时按策略优先 — **missing**：无交互优先级实现。
- provider 429 有限重试/合规切换，达边界暂停说明，不发散任意模型 — partial：broker HTTP 429 有测；model proxy 无重试/退避/白名单切换/暂停策略。
- 降低并发上限后遵守新上限并保留排队/错误证据 — covered：`resource_limits.rs`。

### 040 · 路线图 / M4 生产级验收

- 真实复杂软件任务端到端 — partial：`acceptance_e2e.rs::production_acceptance_parallel_delivery_review_integration_and_verification` 是双文件 synthetic shell 任务；无真实模型/真实编译测试/更复杂返工链路。
- 崩溃恢复/并发故障演练 — covered（synthetic）：`drill.rs::crash_recovery_and_restore_drill_preserves_delivery_and_backups`、`concurrency_faults.rs::parallel_task_fault_is_leased_retried_and_fenced_while_sibling_delivers`、`recovery.rs`；drill 仍为单文件 shell 任务。
- 备份恢复演练 — partial：`drill.rs` 创建并校验备份 + 准备 shadow；未实际激活恢复后的新 Runtime 跑查询，未覆盖缺失 Git commit/secret 扫描。
- 三平台 CI 证据 — partial：本地 macOS + 真实 Linux VM + 真实 Windows VM 全量通过；GitHub Actions 三平台矩阵已写入 `.github/workflows/ci.yml`，但分支未 push，远端 CI 无运行证据。
- 真实模型供应商链路 — partial：`worker_e2e.rs`/`model_proxy_runtime.rs` 用本地 loopback fake provider 验证 SSE/secret 注入/审批/幂等/审计；未连接真实供应商（需凭据/费用授权）。

### 041 · M0 Runtime

- 单实例互斥/按需启动/空闲退出 — covered：`lifecycle.rs` 多项测试。
- 协议认证/握手/帧上限/取消帧 — covered（取消帧无 in-flight backup 取消测试）。
- 订阅语义（head/afterSeq/filter/并发/滞后/断开/关闭） — covered：`engine.rs`。
- 持久化/迁移/回滚/校验和 — covered（正常启动自动 beforeMigration 备份无断言测试）。
- 对象库/损坏检测/GC — covered：`objects.rs`。
- 进程监督/树终止 — covered：`supervisor.rs`、`cli.rs`、`drill.rs`；Windows Job Object 测试已通过。
- 备份/恢复/升级/管理命令 — covered（M0 基础）：`backup.rs`、`restore.rs`、`upgrade.rs`、`cli.rs`；高级升级切换见 037。
- 三平台 IPC/ACL — covered（实际 VM 验证）；`--features platform-tests` 命令在 Cargo.toml 中不存在；Windows objects/backups/token ACL 负测缺口。

## 缺口优先级

### P0 — 行为缺失，优先补实现与测试

1. **038 Git 引用/提交完整性 + Shadow 深度校验**：备份 manifest 增加 Git refs/checkpoint 元数据；`prepare_shadow` 校验任务图、租约、授权引用、Git commit 是否存在，缺 commit/坏对象明确失败且不替换 live；补 missing-commit/corrupt-object/secret-scan/restore-broker 测试。
2. **025 Action Ledger `unknown` 对账与补偿 action**：broker/model 超时/崩溃不应一律 `failed`；启动时把遗留 `dispatched` 对账为 `unknown`（或可核实结果），核实前禁止重发；支持 `compensationFor` 关联补偿 action；补状态转换校验与测试。
3. **037 升级活跃 Swarm 安全切换与租约 epoch**：实现停派工→协作暂停/收敛→checkpoint→切换二进制/重启→旧租约/fencing 失效；补 idle auto-adopt 与启动失败恢复；补升级期间旧 Worker 被拒测试。
4. **034 Dashboard 缺口**：成员/任务详情、对话/接管/预算调整、Teams 层级、Tasks 依赖图/关键路径、主 TUI 状态摘要；补浏览器验证与截图。
5. **027 归档/团队删除**：归档补 decisions/handoffs；prune/team.delete 接入引用与对象 GC；补引用回收测试。
6. **012 团队预算恢复与操作者审计**：`swarm.setBudget` 提升后触发调度；补团队预算耗尽绕过测试；`swarm.budget_changed` 补操作者/原因。
7. **031 主动协作路由与预算配置**：提案消息按关联任务成员定向投递；补 `request_help`/`propose_split`/预算/attempt 约束测试；配置主动消息/推理预算。
8. **032 目标变更与 Action Ledger/权限联动**：goal 变更核对/保留已有 action；权限扩张暂停；运行中任务协作暂停而非立即撤销。
9. **017/035 质量门与沙箱负测**：高风险强制 L2–L4、L1 证据、reviewer 角色检查；macOS/Linux 出站网络拒绝、沙箱不可用拒绝、恶意 Worker 对抗测试。
10. **022/039 规格范围缺口**：非软件模板/导出导入/模板字段；交互会话优先级与 model proxy 429 重试/白名单切换策略。
11. **023/009/036 授权与心跳缺口**：Attached Session delegation、目录/工具派工资格、心跳丢失事件、续租预算/授权校验。

### P1 — 覆盖薄弱，补测试与一致性

- 并发竞争测试：两成员抢任务、两自愈抢最后 attempt、两 takeover、租约/预算并发预留。
- 重启/断线场景：离线消息重启持久性、跨 Runtime 重启按游标追赶、TUI 断线重连、Dashboard 刷新重建。
- 重复提交幂等：重复 `task.complete`/`deliverable.add`；批准 A 不授权 B；Agent 调 `approval.decide` 被拒。
- 备份/恢复：live server 并发写入备份、备份字节不含 secret、恢复任务/成员/对象引用、prune 过期策略。
- 升级：成功迁移后启动失败恢复、自动 beforeMigration 备份断言、取消 in-flight backup。
- 平台：Windows objects/backups/auth.token ACL 负测；Windows standalone writer 暂停测试；`--features platform-tests` 或文档命令对齐。
- 文档：各规格顶部状态已统一更新为“已落地”，并链接到路线图验收记录。

### M4 验收缺口

- 真实复杂软件任务端到端（真实编译/测试/返工/审查/集成）尚无证据；现有 acceptance_e2e 为 synthetic shell。
- 真实模型供应商链路尚未验证（fake loopback 已覆盖协议/密钥/审批/幂等/审计）。
- GitHub Actions 三平台 `swarm-runtime` 矩阵未产生远端运行记录（分支未推送）；本地三平台 VM 证据已有。
- 备份恢复演练需覆盖真实激活恢复后的 Runtime 查询与缺失 Git commit/secret 扫描。

## 审计后已补修复

- **038 备份/恢复**：`manifest.json` 新增 `gitRefs`（project repo / ref / commit），备份校验与 Shadow 恢复检测缺失 Git commit；Shadow 增加任务图/成员/租约/审批/委托/secret 引用/验收状态一致性校验；新增 missing-commit、损坏备份对象、备份无 secret 且恢复后 broker 引用可用的测试。见 `src/backup.rs`、`src/restore.rs`、`tests/support/restore.rs`。
- **025 Action Ledger**：`action.begin` 支持 `compensationFor` 关联补偿 action；`action.update` 校验状态转换；broker/model 传输失败记录 `unknown`；Runtime 启动时把遗留 `dispatched` 对账为 `unknown` 并发出 `action.reconciled_unknown`。新增重启对账/补偿链接测试（`governance.rs`）。
- **012 团队预算**：`swarm.setBudget` 提高额度时重新调度等待任务，`swarm.budget_changed` 记录 `changedBy`/`reason`；新增团队预算耗尽阻断派工、top-up 恢复派工测试（`governance.rs`）。
- **027 归档**：归档文档补齐审批、交接包、Action Ledger 与关键决策事件（goal/proposal/dispute/approval/handoff）。仍缺 prune/team.delete 的引用对象回收与 archive restore-to-execution。
- **跨平台回归**：Linux VM 完整 `cargo test -p tango-swarm --no-fail-fast` `LX_FINAL=0`（含 delivery 并发队列时序测试加固）；Windows VM 完整 suite `FULL=0`；最新会员/模板/交付变更在 Linux 与 Windows 均定向复跑通过。
- **009 派工资格**：`task.create`/计划任务支持 `requiredDirs`/`requiredTools`；调度器只选择能力、目录前缀、工具授权与预算都满足的 idle 成员，不自动扩权，缺资格任务保持 ready；新增测试。
- **017/035 质量与沙箱**：`task.quality_gates` 记录风险必选层（低 L1、中 L1/L2、高 L1/L2/L3/L4）；`task.complete` 强制至少一个客观 L1 证据（digest/refUri/非空结构化 evidence，纯 summary 不足）并补拒绝/通过测试；高风险 review 拒绝 implementer 角色 reviewer；新增高风险层级/ reviewer 角色测试、`confinement_refusal` 单测（高危无沙箱拒绝、低中保持降级）；macOS/Linux loopback 出站拒绝探针已覆盖。
- **039 资源调度**：并发/公平/降低并发遵守均覆盖；model proxy 429/503 有界退避重试（新增 429×2→200 测试，单配置上游禁止未授权模型切换）；任务支持 `interactive: true`，在同等约束下优先于后台工作派发。
- **023 Attached Session**：新增 `member.attach` 专用入口，要求显式 `sessionId`，记录 `member.attached` 与有限 delegation，声明不继承宿主权限。
- **023 Attached Session**：`member.add kind=attached` 要求显式 `sessionId`，不自动继承原会话权限，仅接受显式有限授权并记录 `attachedSessionId`。
- **022 模板**：新增内置 `research-analysis` 非代码团队模板，新增 `template.export`（仅元数据）与 `template.import`（严格校验并拒绝权限扩张字段）；补自动匹配与导出/导入测试。
- **036 续租校验**：`lease.renew` 检查硬预算、成员状态与任务所需能力，失败拒绝续租。
- **027 对象引用**：交付物/归档/团队经验登记 `object_refs`，`archive.prune`/`team.delete` 释放引用，GC 前重新同步剩余 archive/team JSON 引用（保护旧格式文档）再跑 CAS GC，降级归档拒绝 prune；新增测试验证 team.delete/archive.prune 不误删被 deliverable/archive 引用的对象、未引用孤儿对象被回收。
- **036/039**：停滞检测新增 `member.heartbeat_lost`；model proxy 对 429/503 做最多 3 次有界退避重试（单上游，无未授权模型切换）。
- **017/035**：`task.review` 要求 reviewer 具备 reviewer/evaluator 角色或 `review` 能力（implementer 无 review 能力拒绝）；macOS sandbox-exec / Linux bwrap 测试新增 loopback 出站连接阻塞探针（`net-probe.txt=blocked`）。
- **032 目标变更**：新增 `requiredPermissions` 触发权限暂停、保留并核对 Action Ledger（`action_ledger.reconciled_goal_change` + `actionLedger.retainedActionIds`）；`pauseTaskIds` 对有活跃 writer 的任务改为逐任务协作暂停（迁移 13 `pause_requested_at_ms`，writerCheck/renew 返回 `pauseRequested`，`lease.pauseAck` 释放租约，不影响兄弟任务）；补齐约束测试。
- **027 归档恢复**：新增 `archive.restore` 从归档创建新 Swarm（重新授权/预算）；prune/team.delete 的对象 GC 已由下方“027 对象引用”补齐。
- **031 主动协作**：提案按关联任务成员定向路由为 `context_ref` 消息（`routedMembers`），配置 `proactiveMessageBudget` 与 `proactiveReasoningBudgetCny` 限制提案数与估算推理成本；新增 `propose_split`/`request_help` 的 maxAttempts/硬预算约束测试及路由测试。
- **034 Dashboard/TUI**：主聊天状态栏新增紧凑 Swarm 摘要（`swarm N▶ …`，自定义 statusline `{swarm}`），仅在已有 Runtime 元数据时查询、不自动启动 daemon；Dashboard 增加 Swarm/团队层级、任务依赖图与关键路径/阻塞链、任务与成员记录及接管/释放/预算/尝试/授权操作、Activity 的消息/决策/交接视图、Resources 预算/并发调整、详情 dialog；测试断言 Dashboard 操作进入审计；浏览器截图验证见后续说明。
- **037 Runtime 升级**：新增升级 drain（`graceMs` 协作暂停、收敛后 checkpoint、超时取消并恢复 Swarm）、启动 epoch 递增并撤销旧租约/重派（`lease.invalidated_on_restart`）、新版本启动完成后才提交迁移（启动失败回滚快照并写 `upgrade.startup_failed_rolled_back`）、空闲周期探测新二进制并自动进入 prepared/exit 75（`upgrade.adopted_idle`）；`runtime.upgradeStatus` 可查询 drain/upgrade 状态。测试覆盖升级 drain、epoch 失效、启动失败恢复和 idle auto-adopt。
- **022 模板字段**：`TeamTemplate` 补齐并严格校验元数据字段 `preferredModel`、`communicationRules`、`qualityGates`、`toolRequirements`、`skillRequirements`、`rolePrompts`、`rolePreferredModels`、`decompositionStrategy`；角色映射只能指向已声明角色，导出/导入往返保留字段且仍拒绝权限扩张字段（见 `template_metadata_fields_roundtrip_and_reject_invalid_values`）。
- **026 单 Swarm 授权**：`swarm.create` 接受 `allowedActionKinds` 并持久化；`action.begin` 对其做交集拒绝（`rule: "swarm-scope"` + `action.denied`，空列表拒绝全部外部操作），委托子 Swarm 必须显式收窄在父授权内且不自动继承；新增测试覆盖同模板团队 B 借用失败与子委派越界。
- **031 高风险报告**：`report_risk` 绕过主动消息/推理预算上限，固定 `priority >= 10` 与 `highPriority: true`，重复风险按摘要去重并可静音/升级；新增预算耗尽仍接收风险报告与重复告警合并测试。
- **重复提交幂等**：`deliverable.add` 支持每任务 `idempotencyKey` 并对完全相同内容去重（返回 `duplicate: true`、不追加事件）；同一已释放租约的重复 `task.complete` 返回 `duplicate: true`，不重复触发集成/排程事件。
- **并发与重启恢复**：新增并发 `task.create` 在 `maxConcurrency=1` 下只产生一个活跃租约的测试，以及跨 Runtime 重启按持久化 `afterSeq` 游标无缺口续订的测试；恢复演练进一步激活 shadow 并启动真实 Runtime 查询 `runtime.status`/`swarm.get`/`task.list`/备份列表。
