# 041 · M0 Runtime 基础技术规格

2026-12-25 · 技术规格，已落地（实现与验收见 [路线图验收记录](../../../swarm-roadmap-acceptance.md)） · [设计总览](../2026-12-23-swarm-design.md) · [路线图 040](040-roadmap.md)

M0 是 Phase 1 的地基：先交付一个**跨平台、单实例、可恢复、可升级、可备份的本地 Runtime 进程**。它不包含 Swarm 编排器、任务图、Worker、Git worktree 或 Dashboard；这些属于 M1–M4。M0 的验收标准是：在这台机器（以及 macOS / Linux / Windows CI）上，Runtime 能安全启动、被客户端发现、持久化事件与对象、管理子进程、生成并验证备份、在空载时退出，并能失败可回退地升级。

本规格把路线图 040 中 M0 的六项能力落成可实现的接口、存储格式、进程生命周期、错误语义和测试边界。后续里程碑只增加领域表、协议方法和上层模块，不绕过这里的持久化、IPC、进程监督和备份原语。

---

## 1. 范围

### 1.1 M0 必须交付

1. 独立的 `tango-swarm` crate 与 `tango-swarm-runtime` 二进制。
2. Runtime 根目录布局、配置、单实例锁、元数据、按需启动和空闲退出。
3. 版本化 JSONL/RPC 协议与跨平台 IPC 传输（Unix domain socket / Windows named pipe），连接认证。
4. SQLite 迁移框架（WAL、同步、事件追加、事务内发件箱式事件写入）。
5. 内容寻址对象库（SHA-256），原子发布、校验、引用计数与孤儿回收。
6. 跨平台子进程监督原语：启动、优雅停止、强制杀进程树、状态持久化、崩溃遗留标记。
7. 在线备份、校验、对象去重、保留策略与影子恢复；恢复切换必须离线且显式。
8. 升级协商与失败回退：备份先行、schema 迁移要么成功要么恢复快照、协议不兼容拒绝启动。
9. 运行状态、诊断、手动备份/恢复、升级准备等本地管理命令。
10. M0 行为在 macOS / Linux / Windows 三平台的自动化测试；Windows 行为不能只靠 Unix 语义推断。

### 1.2 明确不在 M0

- Swarm 模型、任务图、Scheduler、Coordinator、依赖与重试（M1）。
- Worker 会话、任务租约、探活、接管（M1/M3；原语在 M0 留接口，不先建领域表）。
- Git worktree、分支、集成与冲突解决（M2）。
- TUI/ACP/桌面 Swarm 界面与治理审批流（M3）。
- 远程节点、跨机器 Runtime 联邦、网络监听（后续里程碑；M0 仅本机 IPC）。
- 加密对象库、密钥轮换、沙箱实现（沿用 035 的方向，但在 M3 接入）。

### 1.3 跨平台约束

- 所有持久化格式是 UTF-8 JSON / SQLite，路径以相对根目录的逻辑路径存储；不得把 Unix 绝对路径写进可移植数据。
- IPC 只有在传输建立层分平台；握手、帧格式、错误码、取消和订阅语义共用同一份实现与测试。
- 子进程树终止在 Unix 用独立进程组，在 Windows 用 Job Object（`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`）；不得以“Windows 上忽略”通过测试。
- 文件权限在 Unix 设 0600/0700；Windows 使用当前用户 ACL。测试断言敏感文件不可被同机其他用户读取（Windows 以 ACL 查询或等价断言）。
- 不使用仅 Unix 有的信号语义作为正确性前提；Windows 用控制台/进程关闭事件或管理命令完成同样的停机流程。

---

## 2. Crate、进程与目录

### 2.1 代码边界

新 crate：`crates/tango-swarm`，包名 `tango-swarm`，库名 `tango_swarm`，二进制 `tango-swarm-runtime`。

```text
crates/tango-swarm/
  Cargo.toml
  src/
    lib.rs              # public API 与模块导出
    config.rs           # SwarmConfig、默认值与校验
    paths.rs            # SwarmRoot、逻辑路径、短 socket 路径解析
    protocol.rs         # 握手、请求/响应/事件帧、错误码、版本协商
    store/
      mod.rs            # 连接管理、事务辅助、PRAGMA、迁移入口
      migrations.rs     # 版本化 SQL 迁移与校验和
    events.rs           # 追加事件、查询与订阅需要的游标
    objects.rs          # 内容寻址对象库
    ipc/
      mod.rs            # Transport trait、帧读写、连接限制、认证
      unix.rs           # Unix domain socket 监听/连接
      windows.rs        # Windows named pipe 监听/连接
    engine.rs           # 单写线程、命令路由、广播队列、慢订阅背压
    lifecycle.rs        # 单实例锁、runtime.json、connect-or-start、空闲退出、优雅停机
    supervisor/
      mod.rs            # ProcessSupervisor trait、进程记录与恢复
      unix.rs           # 进程组启动/终止
      windows.rs        # 挂起启动 + Job Object
    backup.rs           # 在线备份、校验、保留、影子恢复
    upgrade.rs          # 升级准备、pending 状态、迁移回退
    cli.rs              # 管理子命令解析
    main.rs             # 二进制入口（serve / connect / admin）
```

依赖保持轻量，不依赖 `tango-core`（Runtime 作为独立进程存在，未来 TUI/客户端可把 `tango-swarm` 当库引入共享协议类型）。实现任务 1 锁定已在 workspace 使用的 `serde`/`serde_json`，并引入 `rusqlite`（`bundled` + `backup`）、`sha2`、随机数来源、`libc`（Unix）和 `windows-sys`（Windows，仅 Windows target）。避免把异步运行时引入核心存储线程。

### 2.2 根目录

解析顺序：

1. 显式 `--root <dir>`（CLI）或测试构造的 `SwarmRoot::at(dir)`。
2. 环境变量 `TANGO_SWARM_HOME`。
3. `<tango home>/swarm`；`tango home` 为 `TANGO_HOME`，否则 Unix `$HOME/.tango`、Windows `%USERPROFILE%\.tango`。

目录布局（相对根）：

```text
root/
  runtime.lock                 # 操作系统文件锁，持有者即唯一 Runtime
  start.lock                   # connect-or-start 的短时互斥，避免并发拉起两个进程
  runtime.json                 # pid/version/endpoint/protocol/schema/startedAt（原子写）
  auth.token                   # 32 字节随机数的 hex；0600
  db/swarm.db                  # SQLite 主库（运行时还有 -wal/-shm）
  run/                         # Unix socket（或短路径回退位置记录在 runtime.json）
  objects/sha256/ab/cdef...    # 内容寻址对象，前两位作目录
  objects/tmp/                 # 对象写入临时文件
  backups/
    objects/sha256/...         # 备份对象去重库
    <backup-id>/
      manifest.json
      database.sqlite
  restore/
    <shadow-id>/               # 影子恢复根，激活前不影响 live root
  upgrade.json                 # 仅在升级准备后存在
  logs/runtime.log             # 结构化追加日志（滚动上限 10 MiB × 3）
```

Unix socket 路径若 `root/run/r.sock` 超过系统上限（保守取 100 字节），改用 `/tmp/tango-swarm-<uid>-<root-hash12>.sock`，创建前检查属主与文件类型，结束后清理；`runtime.json.endpoint` 永远记录实际地址。Windows endpoint 为 `\\.\pipe\tango-swarm-<root-hash16>`，哈希取规范化根路径的 SHA-256。根目录创建时设置 0700（Windows 当前用户专用 ACL）。

### 2.3 元数据与文件格式版本

- `runtime.json` 字段：`protocolVersion`、`schemaVersion`、`runtimeVersion`、`runtimeId`、`pid`、`startedAtMs`、`endpoint`、`authTokenFile`（逻辑文件名，不复制 token）。写入采用“临时文件 + fsync + rename”，防止半写 JSON。
- `protocolVersion = 1`，`schemaVersion` 由迁移表最大版本得出。
- `runtimeId` 首次初始化时生成 UUID，持久化在 `runtime_meta`，重启不变；用于区分同根目录的不同运行实例。
- `auth.token` 缺失时生成，已有则复用；重启不轮换（否则已连接客户端/计划任务全部失效）。文件权限不正确时拒绝启动并提示修复，不静默放宽。token 不写日志、不进事件。

---

## 3. Runtime 生命周期

### 3.1 状态

```text
stopped ──start──▶ starting ──ready──▶ running ──drain──▶ draining ──done──▶ stopped
                       │                    │                   │
                       └──fail──▶ failed    └──shutdown───────┘
```

- `starting`：获取锁、检查版本、准备目录、打开 DB、迁移（必要时备份）、绑定 IPC、写 `runtime.json`、开始接受连接。
- `running`：正常服务；维护线程按间隔执行备份。
- `draining`：`shutdown` / `prepareUpgrade` 时进入；拒绝新的变更型请求（返回 `SHUTTING_DOWN`），允许已订阅客户端读取收尾事件与最终响应。
- `failed`：启动失败或不可恢复损坏；清理本次创建的 socket/元数据，保留日志和已有备份，以非零码退出。

### 3.2 单实例与陈旧文件

启动第一步以非阻塞独占方式锁住 `runtime.lock`（Unix `flock(LOCK_EX | LOCK_NB)`，Windows `LockFileEx` 独占且不共享）。锁失败：

- 读 `runtime.json`，若进程存活且握手成功，说明已有实例；`serve` 返回“已运行”而非再起一份。
- 若进程不存在（或 PID 被复用导致握手失败），在锁可用后清理陈旧 `runtime.json`、Unix socket 和可能的 named pipe 残留，再继续。

锁必须在整个进程生命期持有，不靠 PID 文件判断唯一性（PID 可复用）。关闭前先删除 `runtime.json` 和 socket，再释放锁。Windows named pipe 首次连接模式保证新实例不会抢占同名管道。

### 3.3 按需启动（connect-or-start）

库提供 `ensure_runtime(root, config, now) -> Client`：

1. 尝试连接现有 endpoint 并完成握手；成功即返回。
2. 握手失败且 `runtime.json` 指向不存在的进程，尝试短暂重试（最多 500 ms，覆盖对方刚退出/刚启动），随后抢锁启动。
3. 用 OS 级互斥起进程（Unix `flock` / Windows `LockFileEx` 锁住 `start.lock`）；只有一个调用者拉起 `tango-swarm-runtime serve --root <root>`，其余回到步骤 1。
4. 拉起后限时等待就绪（默认 10 s，参数可设）；超时返回明确错误并保留子进程日志位置。
5. 拉起者不把子进程 stdout/stderr 接在调用者终端上；日志走 `logs/runtime.log`，避免调用者退出导致 Runtime 收到 SIGHUP。Unix 以独立会话启动，Windows 以隐藏窗口启动。

### 3.4 空闲退出

配置 `idleExitSeconds`（默认 60，0 表示禁用；测试可设 1）。维护线程周期检查：

- 条件：没有活跃工作（M0 由可注入的 `WorkloadGate` 提供，默认为空；M1 注册真实 Swarm 工作后接入）、没有受监督且仍在运行的子进程、没有正在进行的备份/升级、没有尚未完成的变更型请求、最后一个事件型订阅已断开或断开超过宽限 5 s。
- 连续满足条件 `idleExitSeconds` 后退回 `draining` 并优雅停机。只读 `status`/`ping` 请求不刷新空闲计时，否则监控探针会阻止退出。
- 因空闲退出后，下一个 `ensure_runtime` 自动启动；退出本身不产生错误。

### 3.5 优雅停机

`runtime.shutdown {graceMs?}` 或进程信号（Unix SIGTERM/SIGINT；Windows Ctrl+C/关闭事件或管理命令）触发：

1. 置 `draining`；拒绝新的变更请求，新的只读请求可以完成。
2. 停止维护定时器，等待进行中的备份与请求到 `graceMs`（默认 5000 ms）。
3. 通知所有订阅者流结束，关闭监听和连接。
4. 终止仍存活且由本实例负责的子进程：先 `stop`（默认等待 3 s），超时强杀进程树。
5. 执行 WAL checkpoint（`TRUNCATE`，失败仅记日志不阻断），关闭连接，fsync 根目录。
6. 删除 socket 与 `runtime.json`，释放锁，以 0 退出（升级准备为特殊码 75，见第 9 节）。

崩溃（kill -9、断电、Windows 进程终止）后的下次启动：SQLite WAL 自动恢复；`supervised_processes` 中 `starting/running` 的记录改为 `unknown` 并发出 `process.recovered_orphaned` 事件（不擅自杀死可能不是本实例启动的 PID）；临时对象文件与未完成的影子恢复根保持原样，由清理/GC 规则处理。

---

## 4. 本机 IPC 与协议

### 4.1 帧格式

每条消息是单行 UTF-8 JSON，UTF-8 换行分隔；不接受内嵌原始换行或超过 `maxFrameBytes`（默认 1 MiB，配置可调，最大 16 MiB）的帧。超限返回 `FRAME_TOO_LARGE` 后关闭连接。字段统一 camelCase。未知字段在请求/响应中忽略（向前兼容），未知 `type` 返回 `INVALID_REQUEST`。

握手必须在前 2 秒内完成，否则关闭。

```jsonc
// 客户端 -> Runtime（首帧）
{"type":"hello","protocolVersion":1,"token":"…","client":{"name":"tango-tui","version":"0.3.0","pid":12345}}
// Runtime -> 客户端
{"type":"hello_ack","protocolVersion":1,"runtimeId":"…","runtimeVersion":"…","schemaVersion":1,"lastEventSeq":42,"pid":1234,"capabilities":["events","backup"]}

// 之后
{"type":"request","id":"c-1","method":"runtime.status","params":{}}
{"type":"response","id":"c-1","ok":true,"result":{…}}
{"type":"response","id":"c-1","ok":false,"error":{"code":"BUSY","message":"…","details":{}}}
{"type":"cancel","id":"c-1"}
{"type":"ping"} / {"type":"pong"}

// 订阅推送
{"type":"event","subscriptionId":"s-1","seq":43,"eventId":"…","occurredAtMs":1760000000000,"kind":"object.put","payload":{…}}
```

规则：

- `id` 由客户端生成，连接内唯一；重复的并发 `id` 返回 `INVALID_REQUEST`。`cancel` 取消仍在排队的非变更请求；已经开始的事务性操作不承诺回滚，返回的结果可能是已提交或 `CANCELLED`（M0 的备份准备阶段可取消）。
- 版本协商在握手完成前进行：支持的主版本为 1；客户端版本不受支持时回复 `error` 帧（`UNSUPPORTED_PROTOCOL`，`details.supported:[1]`）并关闭，绝不继续解释后续帧。Runtime 的 `schemaVersion` 只用于诊断，客户端不得据此假设旧 schema。
- 错误码固定集合：`INVALID_REQUEST`、`UNAUTHENTICATED`、`UNSUPPORTED_PROTOCOL`、`FRAME_TOO_LARGE`、`NOT_FOUND`、`CONFLICT`、`BUSY`、`SHUTTING_DOWN`、`CANCELLED`、`INTERNAL`。错误 message 可读但不得泄漏 token/绝对私有路径。
- token 比较用恒定时间算法。握手前除 `hello` 外的任何帧都返回 `UNAUTHENTICATED` 并关闭。

### 4.2 M0 方法

| 方法 | 参数 | 结果 | 说明 |
|---|---|---|---|
| `runtime.status` | `{}` | `{state,runtimeId,pid,runtimeVersion,protocolVersion,schemaVersion,startedAtMs,uptimeMs,lastEventSeq,activeSubscriptions,activeProcesses,lastBackup:{id,atMs,ok}|null,disk:{objects,bytes}}` | 只读，不刷新空闲计时 |
| `events.subscribe` | `{afterSeq?:u64, kinds?:[string]}` | `{subscriptionId,replayThroughSeq}` | 先补发 `seq > afterSeq` 的历史事件，再无缺口切换到实时；省略 `afterSeq` 表示从当前 head 之后开始 |
| `events.unsubscribe` | `{subscriptionId}` | `{}` | 停止推送并释放队列 |
| `backup.create` | `{kind?:"manual"|"auto"}` | `{backupId,objectCount,databaseBytes}` | 备份完成后返回；期间其他请求可继续执行 |
| `backup.list` | `{}` | `{backups:[{id,createdAtMs,kind,state,verifiedAtMs?,manifestDigest?}]}` | 扫描备份目录与 manifest |
| `backup.verify` | `{backupId}` | `{ok,errors:[…],checkedObjects,databaseOk}` | 不修改备份 |
| `runtime.prepareUpgrade` | `{targetVersion?}` | `{accepted:true}` 后停机码 75 | 仅空闲时可接受；有活跃工作时 `BUSY` |
| `runtime.shutdown` | `{graceMs?}` | `{accepted:true}` 后停机码 0 | |

对象读写与任务/Worker 方法留到后续里程碑；M0 的内部对象库 API 由备份、恢复及单元测试直接使用。

### 4.3 事件订阅语义

- 事件全局按 `seq` 严格递增，由数据库分配；一条事件的 `seq` 等于其所在事务的提交顺序。只有事务提交成功后才对订阅者可见。
- 订阅注册在 Engine 线程内原子完成：先读数据库得到 `replayThroughSeq`，把待补发事件放入该订阅的发送队列，再登记实时广播；实时事件若 `seq <= replayThroughSeq` 丢弃。这样补发与实时之间不丢不重。
- 每个订阅的发送队列上限 2048 条或 4 MiB（先到者）；写线程不阻塞。消费者跟不上时向该连接发送关闭帧 `{"type":"stream_closed","subscriptionId":"s-1","reason":"lag","lastDeliveredSeq":N}` 后关闭该连接；客户端可凭 `lastDeliveredSeq` 重连并从 `afterSeq` 续传。`lag` 是订阅生命周期状态，不新增 RPC 错误码。
- `kinds` 过滤后缀匹配（如 `task.` 匹配 `task.created`）；被过滤的事件不占用该订阅的队列，但 `replayThroughSeq` 仍是注册时的全局位置。
- 事件 payload 不超过 256 KiB；大内容必须放对象库并在事件里放 digest。事件表在 M0 不自动裁剪；后续保留/归档策略只在有明确版本迁移时引入。

---

## 5. SQLite 存储

### 5.1 打开与 PRAGMA

- 单写者：Engine 线程持有唯一的写连接并使用 `BEGIN IMMEDIATE` 事务；审批/查询需要读数据库时使用独立只读连接（WAL 允许读写并行）。禁止在连接处理线程直接写数据库。
- 启动 PRAGMA：`journal_mode=WAL`、`synchronous=FULL`、`foreign_keys=ON`、`busy_timeout=5000`、`wal_autocheckpoint=1000`、`trusted_schema=OFF`。每个连接都设置 `foreign_keys`、`busy_timeout`。
- 启动时先做快速一致性检查（`PRAGMA quick_check(1)`，只读）；失败则进入 `failed`，给出备份/恢复提示，不自动删库重建。发现数据库 `user_version` 高于本二进制支持的版本时拒绝启动（`SCHEMA_TOO_NEW`），不降级写入。
- `runtime_meta` 保存 `schema_version`、`runtime_id`、`created_at_ms`；必须与 `PRAGMA user_version`、`schema_migrations` 最大版本一致，不一致视为损坏/错误迁移并拒绝服务。

### 5.2 迁移

```sql
CREATE TABLE schema_migrations (
  version INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  checksum TEXT NOT NULL,
  applied_at_ms INTEGER NOT NULL
);
CREATE TABLE runtime_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
```

- 迁移是编译进二进制的有序列表 `(version, name, sql)`；校验和是 SQL 文本的 SHA-256。已应用迁移的校验和与代码不符时拒绝启动（防止改历史迁移）。
- 每个迁移在单独事务内执行并写入 `schema_migrations`、更新 `user_version`。迁移失败回滚该迁移，保留旧 schema，进程以失败状态退出。
- 有未应用迁移时，先创建一份自动备份（`kind:"auto"` 且标记 `beforeMigration:true`）；备份失败则不迁移。升级待处理流程见第 9 节；普通启动如果检测到新版本二进制也会先备份。
- M1 之后只能新增迁移文件，不改已发布迁移。

### 5.3 v1 表

```sql
CREATE TABLE events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  event_id TEXT NOT NULL UNIQUE,
  occurred_at_ms INTEGER NOT NULL,
  kind TEXT NOT NULL,
  actor_json TEXT NOT NULL DEFAULT '{}',
  swarm_id TEXT,
  task_id TEXT,
  payload_json TEXT NOT NULL
);
CREATE INDEX events_by_swarm ON events(swarm_id, seq);
CREATE INDEX events_by_task ON events(task_id, seq);
CREATE TRIGGER events_no_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
CREATE TRIGGER events_no_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;

CREATE TABLE objects (
  digest TEXT PRIMARY KEY CHECK(length(digest)=64),
  size INTEGER NOT NULL CHECK(size >= 0),
  created_at_ms INTEGER NOT NULL
);

CREATE TABLE object_refs (
  owner_kind TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  role TEXT NOT NULL,
  digest TEXT NOT NULL REFERENCES objects(digest),
  created_at_ms INTEGER NOT NULL,
  PRIMARY KEY(owner_kind, owner_id, role, digest)
);
CREATE INDEX object_refs_by_digest ON object_refs(digest);

CREATE TABLE supervised_processes (
  id TEXT PRIMARY KEY,
  owner_kind TEXT NOT NULL,
  owner_id TEXT NOT NULL,
  pid INTEGER,
  boot_key TEXT,
  spec_json TEXT NOT NULL,
  state TEXT NOT NULL CHECK(state IN ('starting','running','exited','stopped','failed','unknown')),
  started_at_ms INTEGER NOT NULL,
  ended_at_ms INTEGER,
  exit_json TEXT
);
CREATE INDEX supervised_processes_state ON supervised_processes(state);
```

`events.event_id` 为 UUID；`actor_json` 只含可序列化的主体标识（例如 `{"kind":"runtime"}`），不存凭证。`supervised_processes.spec_json` 保存逻辑命令描述与日志相对路径，不保存环境变量秘密（秘密由调用方以引用传递，M0 测试只验证不落盘）。

### 5.4 原子写入辅助

Engine 内统一通过以下形状写入（伪签名，实际使用闭包与 `rusqlite::Transaction`）：

```rust
pub fn write_tx<T>(
    conn: &mut Connection,
    actor: Actor,
    now_ms: i64,
    f: impl FnOnce(&Transaction) -> Result<(T, Vec<NewEvent>)>,
) -> Result<T>;
```

闭包里的领域修改与事件追加在同一个 `BEGIN IMMEDIATE` 事务中；返回后统一插入事件、提交，再唤醒广播。领域变更抛错时事件也不存在。测试必须验证“业务写入失败 → 无事件、seq 不跳号可继续使用”和“提交后订阅者收到恰好一次”。

---

## 6. 内容寻址对象库

- 算法：SHA-256，小写十六进制 64 位；对象内容不可变，相同内容只存一份。
- 写入 `put(bytes) -> digest`：
  1. 计算摘要与长度；若 `objects` 表已有该摘要，校验磁盘文件大小/摘要（缓存命中仍校验），有缺失或不符按损坏报错并保留现场，不静默覆盖。
  2. 写入 `objects/tmp/<uuid>`（0600），`fsync` 文件；创建目标目录；若目标不存在则 `rename` 到 `objects/sha256/ab/<digest>`（存在则删临时文件）；`fsync` 父目录。
  3. 事务内插入 `objects`（若不存在）并发出 `object.put` 事件；引用由调用方在同一事务中写 `object_refs`。
- 读取 `get_verified(digest) -> Vec<u8>`：读文件并重新计算 SHA-256 与长度；不匹配返回 `INTERNAL`/`CORRUPT_OBJECT`（带 digest），不允许把损坏内容交给备份或 Worker。`stat` 只查表与文件存在性，不重算。
- 引用与 GC：`add_ref(owner_kind, owner_id, role, digest)` 必须与 `put` 或已有对象同一事务；每个对象的释放按引用表精确删除，不按“最后使用时间”猜。GC 删除 `object_refs` 为零且超过安全窗口（默认 1 小时，可配）的对象，先删 DB 行再删文件（文件删除失败留下孤儿文件由下次扫描清理）；同时清理 `objects/tmp` 中超过安全窗口的临时文件。GC 前必须确认没有活跃的备份引用该对象（备份存储独立，不共享引用表）。
- 损坏检测与报告：`doctor` 扫描对象表，列出缺失/摘要不符文件；不自动删除有 DB 引用的损坏对象，提示从备份恢复。

---

## 7. 子进程监督基础

M0 交付的是原语，供 M1 Worker 使用；不启动任何 Swarm Worker。

### 7.1 API

```rust
pub struct ProcessSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>, // 只做内存传递；持久化 spec 不含敏感值
    pub log_dir: PathBuf,
}
pub struct SpawnedProcess { pub id: String, pub pid: u32 }
pub enum StopOutcome { Exited, Signaled, Killed }

pub trait ProcessSupervisor {
    fn spawn(&self, spec: &ProcessSpec) -> Result<SpawnedProcess>;
    fn stop(&self, id: &str, grace: Duration) -> Result<StopOutcome>;
    fn wait(&self, id: &str, timeout: Duration) -> Result<Option<ExitInfo>>;
    fn list(&self) -> Vec<ProcessRecord>;
}
```

- 启动前在 DB 写 `starting` 记录并校验 `spec` 非空；成功后置 `running` 并写 pid/`boot_key`；退出后置 `exited` 或 `failed`，保存退出码/信号与结束时间。进程完成通知由监督线程收取，不在 `Drop` 里同步阻塞。
- PID/reap：Unix 用 `waitpid` 回收，不能让子进程变僵尸；Windows 等待进程句柄并关闭 Job Object。stdout/stderr 由监督层重定向到各自日志文件（追加、0600），不经 Runtime 的 stdout。

### 7.2 跨平台终止树

- Unix：`CommandExt::pre_exec` 调 `setsid()`，使子进程成为新会话/进程组组长；停止先向进程组 `-pgid` 发 `SIGTERM`，等待 `grace`，仍存活则 `SIGKILL` 整组并回收。启动失败或 `exec` 失败要清理已建立进程组。
- Windows：使用 `CreateProcessW` 以 `CREATE_SUSPENDED | CREATE_NO_WINDOW` 启动，创建 Job Object 并设置 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`，将进程加入 Job 后 `ResumeThread`；停止/关闭 Runtime 时 `TerminateJobObject` 并等待，确保后代进程一并退出且不弹窗。不得用 `taskkill /T` 作为唯一机制。
- 测试启动一个会再拉起长睡眠后代的命令（Unix shell，Windows PowerShell/cmd 等价脚本），停止或强杀后等待短时间，断言父子都不再存活；如果测试环境无法可靠检查，用端口/哨兵文件 + 句柄等待实现，不靠猜测。

### 7.3 崩溃恢复

启动时扫描 `supervised_processes` 的 `starting/running` 行，改为 `unknown`，逐条发出 `process.recovered_orphaned` 事件（`pid`、`processId`、`previousState`）。M0 不尝试跨重启判定该 PID 是否仍属于旧进程（Windows `boot_key` 可记录启动标记用于诊断），真正的 Worker 对账与清理属于 M1/M4；这保证不会误杀 OS 复用了 PID 的无关进程。

---

## 8. 备份与恢复

### 8.1 备份目录与 manifest

```jsonc
{
  "formatVersion": 1,
  "backupId": "20261225T083000Z-7f3a",
  "kind": "auto",                     // auto | manual | beforeMigration | beforeUpgrade
  "createdAtMs": 1766651400000,
  "runtimeVersion": "0.3.0",
  "schemaVersion": 1,
  "protocolVersion": 1,
  "database": {"path": "database.sqlite", "size": 123456, "sha256": "…"},
  "objects": [{"digest": "…", "size": 42}],
  "objectStore": "shared"             // 对象位于 backups/objects/sha256/…
}
```

- `backupId` 唯一，包含 UTC 时间和随机后缀；备份目录先写临时名 `.tmp-<id>`，manifest 与内容完成后 fsync 并原子 rename 到最终名。未完成备份不会被 `backup.list` 当作有效备份（可列为 `incomplete` 并提示清理）。
- 数据库快照：用 SQLite Online Backup API 从只读连接复制到 `database.sqlite`，保证一致快照，不阻塞 Engine 写入；完成后对副本执行 `PRAGMA integrity_check`（`quick_check` 快速失败，再完整检查），计算 SHA-256 并 `fsync`。
- 对象：备份只复制 live `objects` 表引用的对象（以及恢复所需的全部已登记对象，宁可多带不漏），逐个读取并校验 SHA-256 后写入共享 `backups/objects/sha256/…`；已存在且校验通过的直接复用。这样大型产物跨备份去重，数据库快照保持自包含全量；这就是 M0 定义的增量方式（对象级增量 + 一致的 SQLite 快照）。
- manifest 在对象文件和 DB 快照都完成后才写入；备份失败的临时目录保留短时间用于排查，但不参与保留排序。

### 8.2 校验、保留与调度

- `backup.verify(id)` / CLI `backup verify`：检查 manifest 格式与版本、DB `quick_check/integrity_check`、DB 文件 SHA-256、manifest 中每个对象在 `backups/objects` 中存在且 SHA-256/长度匹配；返回首个/全部错误，不修改任何文件。校验通过更新内存与 manifest-adjacent 的 `lastVerified` 记录（可选写 `verified.json`，不修改 manifest 本身以便审计）。
- 保留：配置 `backupKeep`（默认 7，最小 1）按成功备份的创建时间保留最近 N 份；清理旧备份目录后，回收不再被任何保留 manifest 引用的备份对象。至少保留最新一份已校验备份；少于 N 份时不删除。`beforeMigration`/`beforeUpgrade` 备份优先于同年龄普通备份保留，但仍受总数上限约束。
- 调度：维护线程按 `backupEveryMinutes`（默认 60，0 禁用）触发自动备份；同一时刻只允许一个备份任务；失败记录事件 `backup.failed` 并在 `runtime.status.lastBackup` 反映，不使 Runtime 崩溃。Runtime 停机不必等待一个刚开始的自动备份（取消并清理临时目录），手动备份属于进行中的请求，最多等待 `graceMs`。
- 备份不能包含 `auth.token`、环境变量秘密、Runtime 日志中的敏感字段；`manifest.json` 只存逻辑信息，不存绝对根路径。

### 8.3 影子恢复与切换

CLI：

```text
tango-swarm-runtime restore --root <root> --backup <id> [--shadow <dir>]
tango-swarm-runtime restore --root <root> --shadow <shadowId> --activate
```

- 第一阶段（可在线，但只写 `restore/<shadowId>`，绝不碰 live root）：校验备份、解包数据库快照和对象到新根；运行 DB integrity、schema 兼容与对象摘要校验；结果写入 `restore/<shadowId>/restore-report.json`（成功/失败原因）。若未来存在架构引用校验（M2 Git 引用）返回警告/阻断时也要在报告中列出；M0 报告格式预留 `warnings`。
- 第二阶段 `--activate`：先获取 `runtime.lock` 独占锁，确认没有 Runtime 在运行；若在运行直接拒绝并提示先停止/使用升级流程。再次校验影子报告成功；把 live root 的数据库、对象、必要状态移入一个 `replaced-<timestamp>/` 保留目录（或原子重命名当前 root 内受管子目录），再将影子目录内容原子切换为 live；任一步失败回滚保持 live 原状。成功后原始备份仍然保留；`runtime.json` 不复活旧 PID，下一次 `ensure_runtime` 正常启动新 Runtime。
- 影子恢复目录不得被自动清理吞掉；`restore` 命令失败也保留报告。测试覆盖：损坏对象、损坏 DB、schema 太新、Runtime 运行中激活、激活失败回滚、成功恢复后启动并读取对象/事件。

---

## 9. 升级与回退

M0 只处理单个本地 Runtime 的就地升级，不引入双版本并行协议。目标：二进制替换后首次启动能辨认协议、备份先行、迁移要么成功要么恢复；旧版本可以在故障时重新启动。

### 9.1 状态文件

`upgrade.json`（仅升级流程期间存在）：

```jsonc
{
  "formatVersion": 1,
  "phase": "prepared",          // prepared | migrating | completed | rolledBack
  "fromRuntimeVersion": "0.3.0",
  "targetRuntimeVersion": "0.4.0",
  "fromSchemaVersion": 1,
  "targetSchemaVersion": 2,
  "preUpgradeBackupId": "20261225T090000Z-4c1d",
  "createdAtMs": 1766653200000
}
```

### 9.2 流程

1. `upgrade prepare --root <root> --to-version <v>`（协议 `runtime.prepareUpgrade`）：Runtime 确认自身空闲（`WorkloadGate::is_idle()` 且无活跃子进程/请求；有活跃工作返回 `BUSY`），生成 `preUpgradeBackupId`（kind `beforeUpgrade`）并验证，写 `upgrade.json` phase `prepared`，进入`draining`并以退出码 **75** 结束。该退出码约定给外部服务管理器/脚本：“可以在准备好新二进制后重启”。
2. 替换二进制由外部安装步骤完成；M0 不自我改写可执行文件（macOS/Linux 正在运行的文件替换风险，Windows 锁定文件）；CLI 文档给出安装步骤。若旧版本被重新启动且看到 `prepared` 指向更高版本，仍可服务但发出 `upgrade.interrupted` 事件，不推进迁移；`upgrade cancel` 可删除状态文件。
3. 新二进制启动：
   - 读 `upgrade.json`；检查 `protocolVersion` 是否在自己支持范围内。不兼容则在打开/修改数据库前拒绝，保留状态文件和备份，退出非零。
   - 仅当 `targetSchemaVersion` 大于当前 schema 才执行迁移；先把 phase 改为 `migrating` 并 fsync，逐迁移事务执行（含校验和检查）。迁移成功后写 `completed`、删除状态文件、更新 runtime meta，发出 `upgrade.completed`，正常提供服务。
   - 任一迁移失败：回滚未提交事务；从 `preUpgradeBackupId` 的影子恢复目录还原 DB/objects 到 live（或直接保留迁移前备份并由 `upgrade rollback` 执行，见下），写 `rolledBack` 与错误信息，**不以半迁移状态服务**，退出非零。旧二进制可再次启动（若旧版本 schema 与恢复后一致）。
4. 手动回退：`upgrade rollback --root <root>` 在 Runtime 停止时执行，等价于从 `preUpgradeBackupId` 做离线恢复；成功时写 `rolledBack` 并保留备份。旧二进制启动不因 `upgrade.json` 存在而被拒绝（除非它检测到 schema 太新，此时应明确提示先 rollback）。
5. 任何阶段都不得让两个 Runtime 同时写同一 root；单实例锁是最终防线。

测试用一个可由测试控制的“假二进制”/库函数模拟新版本执行迁移，避免真的替换测试进程的可执行文件：验证准备备份、退出码 75、协议不兼容拒绝且 DB 未改、迁移成功清理状态、迁移中途失败回滚到备份并保留旧数据、旧版本重启看到状态文件的行为。

---

## 10. 配置与管理命令

### 10.1 配置

读取 `<tango home>/config.json` 的 `swarm` 对象（不存在用默认值）；Runtime 命令行 `--root` 优先，配置里可选 `root`。键使用 camelCase：

| 键 | 默认 | 约束 |
|---|---|---|
| `idleExitSeconds` | 60 | 0 禁用；测试可设 1 |
| `backupEveryMinutes` | 60 | 0 禁用 |
| `backupKeep` | 7 | ≥1 |
| `maxConnections` | 32 | 大于 0；达到上限新连接立即以 `BUSY` 拒绝 |
| `maxFrameBytes` | 1048576 | 4096..=16 MiB |
| `handshakeTimeoutMs` | 2000 | ≥100 |
| `shutdownGraceMs` | 5000 | ≥0 |
| `logLevel` | `info` | `error|warn|info|debug` |

非法配置拒绝启动并给出具体键名；不自动“修正”用户配置。`tango-swarm-runtime doctor` 输出有效配置、根路径、锁/元数据状态、DB schema/完整性、对象健康、备份列表与建议。

### 10.2 二进制子命令

```text
tango-swarm-runtime serve [--root <dir>]
tango-swarm-runtime connect [--root <dir>]          # connect-or-start，然后保持/进入交互? 实际用于演示：输出状态后退出
tango-swarm-runtime status [--root <dir>] [--json]
tango-swarm-runtime stop [--root <dir>] [--grace-ms N]
tango-swarm-runtime doctor [--root <dir>] [--json]
tango-swarm-runtime backup create [--root <dir>]
tango-swarm-runtime backup list [--root <dir>] [--json]
tango-swarm-runtime backup verify [--root <dir>] <backupId>
tango-swarm-runtime restore --root <dir> --backup <backupId> [--shadow <dir>]
tango-swarm-runtime restore --root <dir> --shadow <shadowId> --activate
tango-swarm-runtime upgrade prepare --root <dir> --to-version <v>
tango-swarm-runtime upgrade rollback --root <dir>
tango-swarm-runtime upgrade status --root <dir> [--json]
```

管理命令走同一协议（`status/stop/backup/upgrade`）或离线带锁流程（`restore --activate`、`upgrade rollback`）；`--json` 输出稳定的机器可读 JSON。`connect` 用于验收“运行时按需启动 + 握手”，不做长期前台客户端。退出码：0 成功；1 一般错误；2 用法错误；3 无法连接到 root/启动失败；4 校验失败/损坏；75 升级准备完成、可以重启（`upgrade prepare` 与 Runtime serve 准备停机时一致）。

---

## 11. 线程、并发与不变量

### 11.1 线程模型

- **主/连接管理线程**：监听 IPC，接受连接，按连接起读线程；握手与帧解码在连接线程。达到连接上限直接关闭新连接并返回错误（无需先读帧）。
- **Engine 线程**：唯一写 DB；接收命令、执行 `write_tx`、追加事件、维护订阅注册与广播队列、处理进程退出回调事件。Engine 不执行慢速 I/O（备份、对象大文件写、进程等待交给各自线程/任务），避免一个慢消费者或慢磁盘卡死所有请求。
- **Maintenance 线程**：空闲检查、自动备份、保留清理；与 Engine 通过命令/事件通道交互，不直接持写连接。
- **进程监督线程/等待线程**：每个受监督子进程一个等待任务（或平台事件循环），等待退出后把结果投递到 Engine；终止流程同步等待受 `grace` 约束。
- 广播发送：每个订阅一个队列 + 独立写者/连接写锁；慢连接只影响自己。所有连接写有写超时（例如 5 s），超时关闭连接。

### 11.2 必须成立的不变量

1. 同一 root 同时只有一个 Runtime 写数据库（OS 锁）。
2. 事件只在事务提交后可见，`seq` 单调递增且订阅补发/实时切换无缺口、无重复。
3. 任一对象可被读到时，其内容已经完整写入并校验；损坏对象不会进入备份或被当作正常内容返回。
4. 备份只有 manifest 完整且 DB/对象校验通过才标记成功；失败的备份不影响已有备份。
5. 恢复与升级切换前 live root 始终有一份可回退的已验证备份/原状；任何失败都不会留下半迁移、半恢复的 live 数据库供服务使用。
6. 子进程停止/强杀后不留存活后代；崩溃后不误杀非本实例的 PID。
7. token 与秘密不出现在日志、事件、manifest 和备份里。

---

## 12. M0 验收与测试映射

| 能力 | 自动化验收（在 macOS/Linux/Windows 运行） |
|---|---|
| 多实例互斥 | 同时两次 `serve` 同一 root，只有一个持锁；第二个看到已有实例或明确失败；kill -9 后陈旧元数据可恢复 |
| 按需启动与空闲退出 | 无运行时 `ensure_runtime` 拉起并握手；断开空闲计时后（测试设 1 s）自动退出；再连接再启动 |
| 协议与认证 | 错误 token 拒绝；未握手请求拒绝；协议版本不兼容收到结构化错误并断开；超长帧拒绝；并发请求 id 冲突拒绝 |
| 订阅语义 | 先订阅后写事件、先写事件后订阅、带 `afterSeq` 订阅，各自收到不丢不重；慢订阅被 `stream_closed(lag)` 断开并可续传 |
| 持久化与迁移 | 业务写入失败无事件；提交后事件存在；多次打开迁移幂等；校验和改变拒绝启动；schema 太新拒绝启动 |
| 对象库 | 同内容去重；原子发布后读取；截断/篡改文件读取报错；GC 只删无引用且超安全窗口对象；tmp 清理 |
| 进程监督 | 启动/停止多级子进程树，父子均退出；优雅超时后强杀；退出状态被记录；崩溃重启把旧记录标 `unknown` 并保持无关 PID 不动 |
| 备份 | 在线写入过程中备份成功且 `verify` 通过；缺失/篡改对象或 DB 使 `verify` 失败；保留策略不删最后一份；自动调度触发并记录失败事件 |
| 恢复 | 新根影子恢复成功并可启动；损坏备份/数据库/schema 太新失败不改 live；运行中 `--activate` 拒绝；激活失败回滚 |
| 升级 | 准备阶段产生备份与退出码 75；协议不兼容拒绝且不改 DB；成功迁移清理状态；迁移失败回到备份；旧版本重启行为明确 |
| 管理命令 | `status --json`、`stop`、`doctor`、`backup create/list/verify`、`upgrade status` 退出码与输出稳定 |
| 跨平台 IPC | 同一套协议契约测试在 Unix socket 与 Windows named pipe 两端运行；Windows 路径/ACL/Job Object 测试在 Windows CI 必跑 |

里程碑验收命令（实施完成后由计划最终任务执行）：

```bash
cargo test -p tango-swarm
cargo test -p tango-swarm --features platform-tests   # 需要真实平台的进程/IPC 用例
cargo build --release -p tango-swarm
target/release/tango-swarm-runtime doctor --root /tmp/tango-swarm-accept
```

CI 增加一个矩阵任务（ubuntu-latest、windows-latest、macos-latest），在每平台构建 `tango-swarm-runtime` 并跑 `cargo test -p tango-swarm`；不能只在 Linux 跑平台测试。所有测试用 `std::env::temp_dir()` 下带唯一随机名的根目录并在结束时清理。

---

## 13. 后续里程碑的扩展点

- M1：新增迁移 v2 的 Swarm/任务/租约表，经 Engine 的 `write_tx` 写事件；`WorkloadGate` 变成真实活跃 Swarm/Worker 判定；子进程监督用于 Worker 启动与清理；对象库存 Agent 输出/合并产物。
- M2：Git 引用作为升级/恢复校验的一个 hook；worktree 根目录放在对象/元数据之外的独立受管区域，数据库只存逻辑路径；备份仍只依赖对象与 DB。
- M3：TUI/ACP/桌面通过同一 `tango-swarm` 协议客户端连接；状态与审批成为事件流；secret broker 不写 SQLite 明文，不污染备份/日志。
- M4：在升级、恢复、崩溃演练中验证 Worker 接管、孤儿清理与真实故障注入；本规格的退出码、影子恢复和 `unknown` 标记是演练的输入。

---

## 14. 与既有设计决策的关系

- 继承 000–040 的 User↔Swarm↔Worker 边界、事件溯源、单机 Runtime 所有权、Runtime 接近零常驻成本（按需启动/空闲退出）、对象摘要引用、跨平台一等问题。
- 细化 015（控制面协议）、017（事件溯源）、018（持久化）、019（对象库）、021（跨平台）、025（进程隔离基础）、036（租约原语之前的基础设施）、037（升级）、038（备份恢复）在 M0 的具体形态。
- 不替代 M1–M4 的领域设计；如果后续发现这里的数据结构不足，必须通过新增迁移和协议版本演进，不原地修改已发布格式。
