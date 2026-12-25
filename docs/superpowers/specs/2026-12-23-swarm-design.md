# Tango Swarm design

**Status:** Brainstorming / design in progress
**Date:** 2026-12-23
**Scope:** A first-class local Swarm Runtime for Tango, designed to extend later to general agent teams and cross-machine persistent workers.

> This document is the living design record. Each approved design decision from the brainstorming conversation is appended here. It is not yet an implementation plan.

## Goal

Build a top-tier swarm system rather than a thin wrapper around inter-session messaging. A Swarm should autonomously organize work, coordinate agents, preserve evidence-backed memory, recover from failures, control cost and permissions, and deliver validated results while keeping the user in control.

The first implementation target is **parallel software engineering on one machine**. The architecture must leave clean extension points for general agent teamwork and cross-machine persistent workers.

## Approved decisions

### 1. Runtime boundary and lifecycle

- Swarm runs inside an **independent local Swarm Runtime**, not inside a Leader Session.
- Closing or restarting a TUI window must not terminate an active Swarm.
- Any Tango window can later reconnect to inspect and control a Swarm.
- Runtime starts on demand when the first Swarm is created.
- One Runtime can host multiple isolated Swarms.
- Runtime exits after all Swarms are complete or paused, with no pending work or active workers, following a grace period.
- Runtime restarts from persisted state and reconciles workers, task leases, worktrees and integration state after a crash.

### 2. Member lifecycle

All three member types are supported:

- **Persistent:** retains identity, context and memory; process may sleep and resume.
- **Ephemeral:** exists for a bounded task and can be released after completion.
- **Attached:** an existing Tango Session may join a Swarm.

Logical member lifecycle is separate from operating-system process lifecycle. A Swarm may have many logical members while only a bounded number are running concurrently.

### 3. Existing-session authorization

An existing Session joining a Swarm requires explicit authorization at join time. The user selects the allowed tools, directories and budget. The Session keeps its existing identity and transcript; the Swarm may dispatch only within the granted scope.

### 4. Code isolation and integration

- Every coding task receives an independent Git worktree.
- Completed work enters a serialized integration queue.
- Integration runs automated tests and other acceptance checks.
- Conflicts or failed checks are returned to the responsible Agent for repair.
- Successful work lands first on an independent Swarm integration branch.
- The user's current branch and working directory are not modified automatically.
- Final merge into the user's branch remains a user review/merge action.

### 5. Autonomy modes

Every Swarm must choose one autonomy mode at creation time:

- `guarded` — routine decomposition, dispatch, testing and internal integration are automatic; high-risk operations require approval.
- `autonomous` — runs automatically through validated delivery to the Swarm integration branch within pre-authorized boundaries.
- `supervised` — presents the initial task graph, members and workspaces for approval before execution; afterward it may adapt within the approved goal, scope and risk boundary.

In `supervised`, the approved object is the goal, delivery scope and constraints, not an immutable execution plan. The Coordinator may split tasks, add reviewers within budget, replace an ineffective Agent/model, reorder dependencies and redesign an internal implementation without re-approval. Scope expansion, budget overruns, permission expansion and delivery changes require approval.

### 6. Organization topologies

All five topologies are supported. **Adaptive Hybrid** is the default:

- Hierarchical
- Peer-to-peer
- Competitive
- Pipeline
- Adaptive Hybrid / self-organizing

Topology and autonomy are independent dimensions and can be combined freely. The Coordinator may dynamically change internal organization within the Swarm's approved boundaries. Runtime enforces maximum members, concurrency, recursion depth, budget and permission limits.

### 7. Memory architecture

All five memory layers are supported:

1. Agent private memory
2. Task memory
3. Swarm shared memory
4. Project long-term memory
5. Global experience memory

Shared knowledge is structured and provenance-aware, including source, evidence, confidence, status, scope, version, dependencies and expiry/revalidation metadata.

Knowledge lifecycle is:

```text
discover -> hypothesis -> verify -> confirm -> promote -> revalidate
                         |                         |
                         +-> reject                +-> update / expire
```

Promotion is **evidence-driven and automatic**:

- Unverified conclusions remain hypotheses.
- Code, tests, documents or independent verification can promote knowledge.
- Project memory is isolated by project and can be corrected, revoked and revalidated.
- Global experience requires de-identification and policy checks; it must not leak project-sensitive data.
- Failed approaches and their evidence are retained where useful.
- The user can inspect, edit and delete promoted knowledge.

Context delivery is relevance-based: only affected members receive interface changes, risks and task events by default; unrelated members are not flooded.

### 8. Task graph governance

- Any member may propose task-graph changes, including decomposition, dependency changes, replanning and newly discovered work.
- The Coordinator decides whether to accept or reject each proposal.
- The Runtime validates accepted changes against graph invariants, authorization, scope, budget and resource limits, then commits them durably and atomically.
- Members do not directly mutate the authoritative graph. Proposals and decisions remain auditable.

### 9. Task assignment

The Runtime automatically assigns ready tasks. It considers member capability, current load, authorization, dependency readiness and budget. The Coordinator may request reassignment; members may request or release work. All changes are validated and committed by the Runtime, which remains authoritative. Model selection is separate from member assignment and follows the Swarm's strategy and hard constraints.

Detailed record: [009 · Runtime 自动派工](swarm/009-task-assignment.md).

### 10. Worker progress and deliverables

Workers report progress through structured stage events and attach explicit deliverables. Events are durably recorded by the Runtime and can represent task start, progress, blocking, completion and failure. The Coordinator consumes these events to monitor and coordinate work; the event stream also supports user-facing observability and crash recovery. Deliverables are distinct from free-form status messages and carry evidence/references for validation.

Detailed record: [010 · 结构化阶段事件与交付物](swarm/010-progress-and-deliverables.md).

### 11. Failure recovery and self-healing

The Runtime uses tiered self-healing rather than blindly retrying every failure. It classifies the failure first, then chooses a bounded recovery action such as retrying, adding context, changing model/member, or rolling back. Retries and recovery consume the same task/team budgets and authorization boundaries as normal work. When limits are reached, the cause is ambiguous, or recovery would expand scope/permissions, the task is paused and escalated to the Coordinator or user according to the Swarm's autonomy mode.

Detailed record: [011 · 分级自愈与故障恢复](swarm/011-recovery.md).

### 12. Budgets and resource limits

Every Swarm starts with explicit hard limits, including a team budget and configurable member/task budgets and concurrency ceilings. The user may adjust these limits while the Swarm is running. Alerts and warning thresholds may be tuned, but optimization or autonomy modes cannot override hard limits. Approaching a limit may trigger warnings or replanning; work that would exceed a hard limit is paused until the user adjusts authorization. Budget accounting follows Tango's CNY-anchored pricing policy.

Detailed record: [012 · 硬预算与运行时资源上限](swarm/012-budgets.md).

### 13. Observability and audit

The Runtime provides a real-time event stream and queryable, durable audit log. Users can inspect member and task state, blockers, approvals, cost and integration progress, then retrieve historical decisions and export records. Events are persisted by the Runtime rather than relying on a connected TUI, so clients can disconnect and later catch up. Audit data must identify the actor/source and link changes to the affected Swarm/task/member; sensitive content and credentials must not be exposed by default.

Detailed record: [013 · 实时事件流与审计日志](swarm/013-observability.md).

### 14. Inter-agent messaging

Inter-agent communication is structured-message-first; text is one possible payload, not the protocol. Messages support typed intents such as request/reply, notification, proposal, decision, context reference and acknowledgement. Each message can correlate to a Swarm, task, sender/recipient, event and reply chain. The Runtime provides durable delivery, authorization-aware routing and idempotency; peers may communicate directly when policy permits rather than routing every exchange through the Coordinator.

Detailed record: [014 · 结构化 Agent 消息协议](swarm/014-messaging.md).

### 15. User and agent control surfaces

CLI, TUI and Agent tools are first-class, unified control surfaces over the same Runtime protocol and state model. CLI/TUI let users create, inspect, pause, resume and control Swarms; Agent tools expose only operations permitted by the caller's identity and delegated authorization. No client owns Swarm state. The shared protocol is designed so ACP and future clients can connect without duplicating orchestration logic.

Detailed record: [015 · 统一 CLI、TUI 与 Agent 控制接口](swarm/015-control-surfaces.md).

### 16. Goals and acceptance criteria

A Swarm starts from a user-defined goal plus verifiable acceptance criteria. The Coordinator may help refine ambiguous or incomplete criteria before work proceeds, but must not silently invent product scope. Criteria should link to observable evidence such as tests, artifacts, review outcomes or explicit user decisions. Runtime tracks each criterion as pending, satisfied, failed or blocked and does not equate a Worker-reported completion with Swarm success. If criteria conflict or cannot be verified, the Coordinator must surface that uncertainty rather than claim success.

Detailed record: [016 · 目标与可验证验收标准](swarm/016-acceptance-criteria.md).

### 17. Quality assurance

All four quality-assurance layers are supported and enabled dynamically according to task risk and complexity: implementer self-check/build/unit tests; independent review and requirement-conformance checks; integration/regression/end-to-end validation; and independent evaluation against the original goal and acceptance criteria. Objective evidence takes precedence over model opinions. The Runtime must not allow an Agent to approve its own work as an independent review. Higher-risk work triggers deeper verification; simple changes avoid unnecessary stages. Retries and rework remain subject to the Swarm's budget and attempt limits.

Detailed record: [017 · 风险驱动的四层质量保障](swarm/017-quality-assurance.md).

### 18. Retry and rework limits

Every Swarm sets a global hard cap on attempts at creation time; individual tasks may set lower caps. Failure recovery and quality rework share the task attempt accounting, so changing the recovery mechanism does not reset the limit. The Coordinator may stop earlier but cannot exceed the cap. Users may adjust limits while the Swarm runs, subject to the existing authorization and budget controls. Exhaustion pauses the affected task and escalates according to the autonomy mode; it never silently reports success or retries indefinitely.

Detailed record: [018 · Swarm 与任务尝试次数上限](swarm/018-attempt-limits.md).

### 19. Human pause and takeover

When the user pauses a Swarm or takes over a task, the Runtime stops new dispatch immediately. Running Workers receive cooperative pause requests and stop at safe points, persisting progress and deliverables while retaining their worktree and task state. Swarm/task states distinguish `pause_requested` from safely `paused`. A configurable grace period bounds cooperative shutdown; if a Worker cannot reach a safe point, the Runtime isolates or terminates it according to policy and records the outcome. User takeover is not granted write access to a Worker worktree until the Runtime confirms the Worker has stopped writing and the task lease is safely transferred. Resume revalidates workspace state and leases before dispatching again.

Detailed record: [019 · 安全暂停与人工接管](swarm/019-pause-takeover.md).

### 20. Persistence architecture

The local Swarm Runtime uses SQLite in WAL mode for transactional state, a transactionally appended event log, and a file-backed object store for large artifacts. Swarm/task/member graphs, leases, budgets, authorization, messages, approvals, memory indexes and audit metadata live in SQLite. State changes and their corresponding events commit in one database transaction. Large reports, patches, test output and other deliverables live under the Swarm object store and are referenced by content-addressed or integrity-checked metadata; existing Session JSONL and Git worktrees remain authoritative for transcripts and source history. The Runtime owns migrations, recovery checks, atomic object publication and retention.

The first phase requires no PostgreSQL, Redis or Kafka. Future remote Workers communicate with the Runtime protocol and do not access the local SQLite file directly.

Detailed record: [020 · SQLite WAL、事务事件日志与对象存储](swarm/020-persistence.md).

### 21. Cross-platform local IPC and protocol

macOS, Linux and Windows are first-class Swarm platforms. Clients and Runtime use one transport-independent JSONL/RPC application protocol over a native local IPC abstraction: Unix-domain sockets on macOS/Linux and Windows named pipes on Windows. OS-native access control is supplemented by Runtime identity and authorization checks. The application protocol does not depend on transport details, allowing a future authenticated remote transport without changing task/message semantics. Process supervision, file locking, filesystem paths/permissions, shutdown and SQLite handling must use cross-platform abstractions and receive CI coverage on all three platforms.

Detailed record: [021 · 跨平台原生 IPC 与统一协议](swarm/021-cross-platform-ipc.md).

### 22. Team templates and scenario catalog

Swarm supports built-in, user-defined and project-level team templates, with intelligent template selection as the default. Templates are versioned, adaptable and importable/exportable. Non-coding teams must work without Git, a compiler or a test suite. Templates define roles, responsibilities, capabilities, preferred models, topology, communication rules, verification requirements, budget/concurrency recommendations, tools, skills, prompts and decomposition strategies. Templates never silently grant permissions or override hard limits.

The built-in catalog is not coding-only. It expands across work scenarios such as software engineering, full-stack delivery, bug fixing, code review, research, fact checking, architecture, documentation, product planning, data analysis, operations/incident response, security review, migration, content production and general-purpose collaboration. Scenario templates may share Runtime primitives while defining different roles, artifacts, acceptance criteria and quality gates. The Coordinator can select and adapt a scenario template to the goal, but must show the selected composition and ask for required creation-time choices.

Detailed record: [022 · 跨场景 Swarm 团队模板](swarm/022-team-templates.md).

### 23. Role capabilities and authorization

Templates and roles declare the skills, tools and MCP capabilities they need; they do not grant them. The Runtime merges these requests with platform/repository policy, user-granted Swarm and member scopes, risk mode, directory/tool restrictions and hard budgets, then issues each member the minimum authorized capability set. Capability availability and authorization are distinct: missing optional capabilities may be omitted, while a required capability that is unavailable or denied makes the assignment infeasible and is reported for replanning or user approval. No role, template, Coordinator or model can expand permissions implicitly. Existing Sessions retain their identity and receive only the explicitly approved Swarm delegation.

Detailed record: [023 · 基于角色需求的最小能力授权](swarm/023-role-capabilities.md).

### 24. Versioned task handoff

When a task changes owners, the Runtime uses a versioned handoff package rather than copying an entire private session transcript or relying on a one-line summary. The package captures the goal and acceptance criteria, current task state, decisions and rationale suitable for sharing, failed approaches/evidence, remaining work, deliverable and workspace references, validation status, and the exact delegated capability scope. The package itself does not grant permissions. The incoming member must acknowledge/read the package before the Runtime transfers the unique task lease; the outgoing member must be stopped from writing before the new owner is activated. Handoffs are auditable, immutable by version, and may be superseded by a later package. Private chain-of-thought and unrelated session content are excluded; evidence and concise decision summaries are shared instead.

Detailed record: [024 · 版本化任务交接包](swarm/024-handoff.md).

### 25. External actions and side effects

The Runtime records all external operations in an Action Ledger, not just high-risk writes. Before dispatch it classifies risk, checks authorization and durably commits the intent and event together. Retries and handoffs preserve the logical action ID. A timeout or crash after dispatch means the outcome is unknown, not that the action failed. Reconcile using external evidence before retrying; never blindly replay an irreversible effect. Compensations are separately authorized and audited actions. Local transactions cannot guarantee exactly-once execution in external systems.

Detailed record: [025 · 外部操作账本、风险分类与补偿](swarm/025-action-ledger.md).

### 26. Local risk and approval policy

The local Runtime has no separate administrator account. The OS user who owns the Tango configuration and runs the Runtime can tighten the built-in risk and approval baseline for their own Swarms. At creation, that user explicitly authorizes each Swarm within those limits. The Runtime applies the most restrictive applicable rules. Neither an autonomy mode nor an individual approval overrides a prohibition. Organization administration is outside the local phase.

Detailed record: [026 · 本机用户与 Swarm 风险授权](swarm/026-local-risk-policy.md).

### 27. Archive and long-lived teams

Every completed Swarm is automatically archived. Retention is tiered by data class: durable decision/acceptance summaries, final deliverables and required audit evidence are retained according to policy; transient logs, scratch artifacts and worktrees may expire and be garbage-collected. Users can inspect and restore an archive while its required objects remain retained. A user may additionally promote a successful team into a long-lived team profile that retains member identities, role relationships and evidence-backed project experience for reuse. Long-lived profiles do not keep workers running by default and never carry forward permissions, credentials or budget grants; each new Swarm requires fresh explicit authorization and current policy checks.

Detailed record: [027 · 自动归档与长期团队](swarm/027-archive-and-teams.md).

### 28. Long-lived team learning

Long-lived teams automatically produce structured retrospectives based on evidence from completed Swarm runs. They may optimize role/task allocation, model matching and collaboration workflows inside the existing authorization, budget, autonomy and quality boundaries. Each proposed and applied profile change is versioned with its supporting evidence, observed outcomes and rollback point. Users can inspect, revert or pin a version. The learning loop cannot self-expand permissions/budgets, weaken acceptance criteria, or claim causality from insufficient or confounded observations. Personal/project data remains scoped; only approved de-identified general experience may feed global model/team performance knowledge.

Detailed record: [028 · 长期团队复盘与证据驱动优化](swarm/028-team-learning.md).

### 29. Swarm of Swarms

Swarm supports recursive delegation and coordination between long-lived teams and active Swarm runs. A parent Swarm may delegate a scoped subgoal to a child team/Swarm and receive structured status, versioned deliverables, evidence and acceptance results; teams may also negotiate directly where policy allows without exposing private context. Parent and child retain separate task graphs, members, memory scopes and audit trails, while Runtime enforces lineage, a hard recursion-depth limit, global concurrency and one hierarchical budget ledger. Budget is reserved/attributed once across the hierarchy to prevent duplicate charging. Child permissions are an intersection of parent delegation, the child's own explicit grants and built-in/local/repository policy; no child can amplify authority. Completion rolls up only when the parent's own acceptance criteria are satisfied.

Detailed record: [029 · Swarm of Swarms 与递归委托](swarm/029-swarm-of-swarms.md).

### 30. Conflict resolution

Multi-team disagreements use evidence-first tiered arbitration: objective tests/data/contracts; bounded direct negotiation; common Coordinator decision; independent review for major disputes; and user decision when goals, authority, budget or material irreversible risk are involved. Arbitration cannot weaken safety, authorization, quality or budget gates or bypass the prohibition on self-approval.

Detailed record: [030 · 多团队冲突仲裁](swarm/030-conflict-resolution.md).

### 31. Proactive collaboration

Agents may proactively surface relevant evidence, risks, interface needs and opportunities; propose new or changed work; and request assistance or a task reassignment. These are proposals/requests, not direct mutations: the Coordinator decides task-graph changes and the Runtime validates and assigns work. A member cannot silently start unassigned work, spend beyond its limits, access another member's workspace, expand permissions or broadcast irrelevant context. Runtime applies deduplication, relevance routing, rate/token budgets and quieting/escalation policies so proactive behavior does not become notification spam. Urgent evidence of a safety/security risk is immediately surfaced through the incident channel, while still not authorizing the proposing Agent to take prohibited actions.

Detailed record: [031 · Agent 主动协作](swarm/031-proactive-collaboration.md).

### 32. Goal versioning and incremental replanning

Swarm goals are versioned. Mid-run goal changes produce an impact analysis covering reusable work, work requiring revalidation, cancelled tasks, new tasks, dependencies, budget/time deltas and risks. The Coordinator incrementally replans; the Runtime validates and commits. Scope/budget/permission changes require the corresponding approval. Completed external side effects are not undone by rewriting the goal and are reconciled through the Action Ledger.

Detailed record: [032 · 目标版本化与增量重新规划](swarm/032-goal-versioning.md).

### 33. Creation experience

Natural language, interactive wizard and declarative file creation are all supported. Natural language is the default entry point; advanced settings are progressively disclosed. All three use the same Runtime creation API and produce the same Swarm definition. No entry skips creation-time autonomy selection, hard limits or required authorization.

Detailed record: [033 · 统一创建入口](swarm/033-creation.md).

### 34. Command center UI

The Swarm command center is delivered as a single web dashboard served by the Runtime, accessible in a browser and embedded in the existing Tauri desktop window. The Tauri app is the existing `desktop/` shell, not a separate native app per platform. Navigation covers overview, teams, tasks/dependencies, live activity, deliverables/evidence, resources/cost and approvals; members/tasks can be opened within authorized scope. The main conversational UI shows a lightweight status summary.

Detailed record: [034 · Swarm 指挥中心](swarm/034-dashboard.md).

### 35. Worker sandbox and credential isolation

Workers execute under OS-enforced sandboxing on macOS, Linux and Windows, with filesystem visibility scoped to their worktree/temp areas and explicitly granted paths; network egress is denied by default and allowed only according to policy. Long-lived credentials are held by the Runtime's secret broker and never placed in Worker environment, context or files; the broker validates identity/task/scope and injects credentials or issues short-lived scoped tokens for authorized service calls. External content is untrusted data and cannot grant capabilities. If required platform isolation is unavailable, high-risk execution is refused rather than silently run unsandboxed.

Detailed record: [035 · Worker 执行沙箱与凭据隔离](swarm/035-sandbox-secrets.md).

### 36. Worker process model, leases and heartbeats

Each active Worker is a Runtime-managed headless Tango Session connected to the Runtime over its authenticated local protocol; it does not open the Swarm database directly. Tasks are granted via a unique lease containing owner, attempt number, expiry and fencing token. Workers renew leases and send heartbeats; liveness is separate from structured progress and acceptance evidence. Only the current valid lease holder may write, so retries, handoffs, takeover, crashes and nested delegation cannot create two concurrent writers with valid rights. Runtime supervises start/pause/resume/stop/kill and process-tree cleanup, distinguishing process exit, heartbeat loss and lease expiry before retrying, handing off or pausing.

Detailed record: [036 · Worker 进程、租约与心跳](swarm/036-worker-leases.md).

### 37. Runtime upgrades and compatibility

Installing a new Tango binary does not terminate an active Runtime. With no active Swarms, the Runtime upgrades automatically after its idle grace period. With active work, it waits for completion or user-initiated upgrade, stops dispatch, brings Workers to safe pause points, persists leases/checkpoints and atomically switches binaries. Before schema migration the Runtime takes a verified snapshot; migration runs transactionally, then clients reconcile via protocol version negotiation and saved event cursors, and tasks recover under new Workers. Old Workers cannot retain valid write leases across the handoff. Incompatible protocol versions are refused explicitly. A failed upgrade can be rolled back using the previous binary and pre-migration snapshot; dual-Runtime rolling upgrades are out of scope for phase one.

Detailed record: [037 · Runtime 升级与兼容性](swarm/037-runtime-upgrades.md).

### 38. Local backup and verified restore

The local Runtime provides scheduled incremental backups of SQLite, object-store manifests/objects, and Git/worktree recovery references, with integrity verification and retention policy. Restore is one command and first reconstructs into a shadow directory/new Runtime, verifies database, artifacts, leases, task graph and Git references before the user switches to it; it does not overwrite the only existing copy. Secrets are not included in backups, only broker references. Recovery procedures are exercised automatically in tests. Remote/cloud backup is a future extension.

Detailed record: [038 · 备份、恢复与灾难恢复](swarm/038-backup-restore.md).

### 39. Local resource and model concurrency scheduling

The Runtime owns a unified local resource ledger covering CPU/RAM/GPU capacity, local model concurrency and cloud provider usage/rate limits. Swarm/member/task quotas, admission reservations, fair queues and backpressure prevent unbounded parallel model requests or overloading local inference services. Interactive Tango sessions may have higher priority than background Swarm work according to policy. Provider rate limits trigger bounded backoff and failover only within the allowed model set; pressure may defer or sleep workers and is visible in events and the dashboard.

Detailed record: [039 · 本地资源与模型并发调度](swarm/039-resource-scheduling.md).

### 40. Three-phase delivery roadmap

The product has three phases. Phase 1 delivers a local, end-to-end software engineering Swarm on macOS, Linux and Windows. Its five internal milestones are M0 Runtime foundation (service, SQLite/events, IPC, lifecycle, upgrades and backup), M1 task collaboration (goal/acceptance, graph, Coordinator, scheduling, Workers/leases), M2 engineering delivery (worktrees, serial integration, quality gates, rework and Action Ledger), M3 control and governance (CLI/TUI, shared Web Dashboard/Tauri, authorization, approvals, budget and audit), and M4 production acceptance (crash/concurrency/restore drills, three-platform CI and real end-to-end engineering work). Phase 2 adds general work scenarios, long-lived teams and learning. Phase 3 adds authenticated remote workers, distributed scheduling and recovery. The milestones are not additional product phases.

Detailed record: [040 · 三阶段产品路线图](swarm/040-roadmap.md).

### 41. M0 Runtime foundation technical design

M0 is an independent local `tango-swarm-runtime` process with a single OS lock per root, on-demand start, idle exit, versioned JSONL/RPC over a Unix domain socket or Windows named pipe, token auth, a single-writer SQLite WAL database with versioned migrations and append-only globally sequenced events, and a SHA-256 content-addressed object store. It also owns cross-platform process-tree supervision (Unix process groups, Windows Job Objects), verified online backups with object-level dedup, retention and shadow restore with explicit offline activation, and fail-safe upgrades using a pre-upgrade backup, transactional migrations, protocol rejection and rollback. Push-style event subscriptions replay from a cursor and switch to live without gaps or duplicates; slow consumers are closed with a resumable lag cursor. Domain tables for Swarms/tasks/workers, Git integration and UI remain in M1–M4 and build on these primitives.

Detailed record: [041 · M0 Runtime 基础技术规格](swarm/041-m0-runtime.md). Implementation plan: [Swarm M0 Runtime Implementation Plan](../plans/2026-12-25-swarm-m0-runtime.md).

### Model intelligence and routing

All model-intelligence capabilities are supported, with **`balanced` as the default scheduling strategy**:

- Dynamic capability profiles based on observed performance.
- Intelligent task-to-model matching.
- Automatic escalation and de-escalation with diagnosis of failure causes.
- Hybrid local/cloud model routing.
- Maker-checker, debate, tournament and consensus workflows.
- Learning from actual task outcomes.

Supported user-selectable strategies:

- `quality`
- `balanced` (default)
- `economy`
- `speed`
- `local-first`
- `custom`

Hard constraints such as model allowlists, local-only policy, trusted endpoints, per-task limits and budgets override optimization preferences. Model performance is tracked by task type, difficulty, model version and provider instance, not as one undifferentiated score.

## Target architecture direction

The Swarm Runtime should be a deterministic control plane separate from model reasoning:

```text
Human / TUI / CLI / ACP
          |
   Swarm Runtime (durable)
   - swarm registry
   - task/dependency graph
   - scheduler and leases
   - message/event bus
   - memory and provenance
   - permissions and approvals
   - budgets and model router
   - worktree/integration queue
   - recovery and observability
          |
   Coordinator Agent(s) + Worker Sessions
```

The Runtime owns state transitions, leases, limits, authorization, process lifecycle, persistence and recovery. Agents propose plans, perform reasoning and produce artifacts; they do not directly own the correctness of the distributed state machine.

## Current constraints to address in design

The existing Tango primitives are useful but insufficient by themselves:

- Mail is file-based, text-only and lacks task correlation, acknowledgement, priority and durable request/reply semantics.
- `/bg` is largely one-shot and does not provide a persistent duplex worker control channel.
- There is no durable task graph with dependencies, claims, leases, retries, fan-in or barriers.
- Worktree and background registries need concurrency-safe ownership and recovery.
- Integration currently lacks a Swarm-level queue, validation gate and conflict feedback loop.
- Current worker authority and permission routing are not scoped per Swarm/member.
- Budget is primarily per-session; a Swarm needs team, member and task budgets using CNY accounting.
- There is no independent Swarm event/observability plane or crash-resumable run record.

## Still to design

- Swarm, member, task, artifact, event and memory schemas.
- Coordinator/worker lifecycle and process supervision.
- Task graph scheduling, leases, retries, cancellation and dynamic replanning, including proposal/decision/commit semantics and capability-aware automatic assignment.
- Structured messaging and shared blackboard semantics.
- Approval, permission delegation and risk classification.
- Model routing policy and evaluation data model.
- Integration queue, verification gates and conflict repair protocol.
- Recovery guarantees and idempotency rules.
- CLI/TUI/ACP user experience.
- Testing strategy, migration and documentation surface.
- Extension protocol for future remote workers.

## Design rule

Every subsequent approved design decision in this brainstorming process must be appended to this file before implementation planning begins.
