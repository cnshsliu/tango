# Swarm 三阶段验收记录 · 2026-12-27

依据 [040 路线图](superpowers/specs/swarm/040-roadmap.md) 和 [总设计](superpowers/specs/2026-12-23-swarm-design.md)。[009–041 历史审计](swarm-phase1-gap-audit.md) 的基线是 `d30f2a1c`，以下按实际运行的交付路径更新，不把历史条目全部改为通过。

## 版本与环境

- 分支 `tango/swarm-m0`。`183bc450` 为 Swarm 产品代码与跨机脚本版本，`3bc99630` 只更正 `tango-core` 测试等待条件，不改变运行时代码。迁移 015–018 依次为通用任务、记忆、远程节点、本地资源配额。
- 两台 VM 的基线为同一份 `git archive`（`Cargo.toml Cargo.lock crates shared docs README.md scripts/swarm-ssh-e2e.py`），SHA-256 `4efeb99b8a7c5543fc5bccced28338e7b81c63a889b29cf5a49b03e484079726`。五模板复验时同步了 `bb6d1b35` 的 `crates/tango-swarm/tests/support/general_work.rs`，这是基线以来 Swarm crate 唯一变更的文件。两端文件与本地提交的 SHA-256 均为 `61b229322050f678b9b114c0247c4da247f0a6acb66b9c37ee36b4d4fbf4e653`。Linux 与 Windows 测的是 Swarm crate，不是所有客户端。
- 本机日志在该 worktree 的 `target/`，不提交原始日志。按 `test result:` 行累加，失败、忽略和过滤分别核查；另查 `--show-output` 中沙箱条件跳过提示 `SKIPPING`。

| 范围 | 结果 | 本地证据 |
|---|---:|---|
| macOS · workspace 并行（五模板复验） | 85 组，1069 通过 | `verified-workspace.log` |
| macOS · workspace 串行（新增四个模板测试前的基线） | 85 组，1065 通过 | `accept-workspace-serial.log` |
| Linux VM · Swarm（五模板复验） | 56 组，428 通过 | `verified-linux.log` |
| Windows VM · Swarm（五模板复验） | 56 组，413 通过 | `verified-windows.log` |
| macOS · 独立 TUI | 599 通过 | `accept-tui.log` |
| macOS · desktop Rust 库和集成测试 | 14 + 6 通过 | `accept-desktop.log` |
| macOS release worker ↔ Linux debug Runtime | 3 段 SSH 验收 | `final-current-release.log`、`verified-ssh.log` |

以上最终 Rust 测试均为 0 失败、0 忽略、0 过滤；三个平台的 Swarm 输出均无 `SKIPPING`。串行基线不重复计入并行复验；并行复验新增四个模板用例。首次并行复验时，进程测试在监听器回调前读到了已结束状态，导致 1 项断言失败及 15 项共享锁中毒。`3bc99630` 改为等待回调并核对进程 ID 与最终状态，未改生产行为。修正后按原并行参数复验。`docs-check`、`hook-guard --check` 均通过。

## 路线图与可复验行为

下列测试名为 `crates/tango-swarm/tests/support/` 中的 Cargo 集成测试目标。各行是对应验收路径，不表示每项推演场景都做过真实生产演练。

| 阶段 | 验收证据 |
|---|---|
| 1 · M0 | `lifecycle`、`engine`、`store_events`、`upgrade`、`backup`、`restore`：单实例、原生 IPC、事务事件、迁移回滚、备份损坏和缺失 Git 提交检测。 |
| 1 · M1–M2 | `planner`、`worker_supervision`、`delivery`、`acceptance_e2e`：任务依赖、并行租约、审查、返工、串行集成、验收。验收 fixture 用预设任务图与命令，非开放式模型自主编程。 |
| 1 · M3–M4 | `dashboard`、`governance`、`resource_limits`、`model_proxy_runtime`、`sandbox_isolation`、`drill`：权限与预算、资源排队与释放、限流、进程树、故障恢复。Linux 用 bubblewrap；macOS 用 sandbox-exec；Windows AppContainer 验证拒绝回环网络和越界写入。 |
| 2 · 通用工作 | `templates`、`planner`、`general_work`、`worker_e2e`：五种非编码场景选择与规划；五种模板现在都实跑 Runtime workspace Worker、报告交付、独立审核和验收，研究任务另验证下游 SHA-256 交接；缺失、篡改不放行。使用确定性本地命令，不是五个场景各自使用真实供应商的实地交付。 |
| 2 · 长期团队 | `memory_e2e`、`team_learning`、`delegation`、`arbitration`：五层记忆、证据失效和重验证、可比运行、版本固定与回滚、递归深度、授权上限、跨团队仲裁。 |
| 3 · 节点 | `remote`、`remote_gateway`、[跨机脚本](../scripts/swarm-ssh-e2e.py)：注册、身份固定、容量和人民币预算、续租、超时释放、重启隔离、异节点重派。组织角色见[设计](swarm-organization.md)，不是多租户产品。 |

### 工程交付的具体判据

Unix `acceptance_e2e` 中两个实现者分别交付 C 解析和计价模块。独立 reviewer 编译执行单元检查，拒绝首轮接受非法数字的解析器；断言有 `task.rework_required`、解析器尝试号为 2、计价模块为 1。下游在集成结果上用 `cc -Wall -Werror` 编译命令行程序并检查六组输入，验证三个源文件都在独立集成分支，用户 `main` 保持原状。Windows 走独立的文件交付夹具，不计为 C 编译证据。

### 五种非编码模板的验收判据

研究分析、文档、本地化、产品规划和运营各自启动 Runtime，执行无 Git 任务图。每份报告包含场景文本和任务 ID。测试从 CAS 读取并校验报告，拒绝实现者自审，再让独立审核进程核对报告内容。审核前后的尝试号、交付 ID 与摘要必须一致。即使计划中的其他任务也进入审核，最终 `c1` 验收证据仍必须指向指定中风险任务已通过审核的报告，不按交付列表顺序选取。

### 跨机交付的具体判据

[操作说明](swarm-ssh-e2e.md)。两台机器、两个独立密钥和节点身份；alpha、beta 在同一台 macOS 主机上，Linux 运行协调端。不是三台物理机。

1. alpha 经强制命令上传报告，Linux 侧独立 `worker review` 进程实际读取当前尝试的 CAS 副本，下游复制前置报告，结果 SHA-256 为 `c1cda26362828b69266512052b97cb3729e3b052e4ade47c0a1e3383defe73c7`。审核由操作员 SSH 启动，未给远端 worker 增加 `task.review` 权限。
2. 持有租约并续租后重启 Runtime，旧通道关闭或拒绝发布，确认无过期交付。新尝试交付 `attempt:2`，预留归零。
3. alpha 显式断开，持续运行的 beta 从空闲转为接管第二次尝试，再执行另一任务并正常停止。超时释放另由可控时钟测试覆盖。不是主机断电、三机容灾或长时间稳定性测试；fencing 保证旧写入不能提交，不保证立即杀死不可达主机进程。

## 复验入口与限制

```sh
cargo test --locked --workspace --no-fail-fast -- --include-ignored --show-output
cargo test --locked --manifest-path tui/Cargo.toml --no-fail-fast -- --include-ignored
cargo test --locked --manifest-path desktop/src-tauri/Cargo.toml --no-fail-fast -- --include-ignored
cargo test --locked -p tango-swarm --no-fail-fast -- --show-output
cargo build --locked --release -p tango-swarm
cargo build --locked -p tango-guard
target/debug/tango-guard docs-check
target/debug/tango-guard hook-guard --check
```

真实 SSH 需要已认证、固定主机密钥的专用 Linux 测试账号。模型请求使用本地可控 HTTP/SSE 服务，不声称已验证付费供应商。按约定未推送、未合并、未修复或重跑托管 CI。`cargo clippy --locked -p tango-swarm --all-targets` 有警告，不代表 `-D warnings` 通过；整个 crate 仍有历史格式差异。