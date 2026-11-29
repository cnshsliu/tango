# /snapshot 命令设计 · 快照目录明细与清理

> 2026-11-29。背景：tar 回退快照曾在 `~/.tango/snapshots/` 无声堆到 31 GB（会话开在 `~`，
> 每回合两次截断的 tar，失败不删、无过期）。同日已修 `git-snapshot.ts`（失败删残片、`~` 不打包、
> 排除依赖树、体积上限、7 天过期）并给 `/doctor` 加了 `snapshots` 行。本设计给用户一个直接看、
> 直接清的命令。用户已批准（2026-11-29）。

## 命令

`/snapshot [size|prune [7d | <N>d | all | <id>]]`

- **`/snapshot`**（= `size`）：只读 viewer，按会话列目录明细：短 id、大小、文件数、最近活动、
  会话 cwd 与话题（会话日志还在时；不在了标 "session gone"）。顶部总量与目录路径。git 仓库的
  checkpoint 存在 `refs/tango/checkpoints/`，不占这里，表尾一句说明。
- **`/snapshot prune`**：清掉 **≥ 7 天没动**的会话目录 —— 与自动策略同一条线（`STALE_SESSION_MS`）。
- **`/snapshot prune <N>d`**：天数改为 N。
- **`/snapshot prune all`**：全部。
- **`/snapshot prune <id>`**：指定会话；前缀解析与 `resolveSessionId` 同一规则（id 前缀，或 uuid
  末段 12 位），但对快照目录名匹配 —— 会话日志已删的目录也能点名。无匹配/多义 → 报错。
- **当前会话永远不动，除非点名它**：被删的只是工作区备份，不丢用户文件，但那个会话的 rewind
  就没了；点名即知情。不加二次确认。
- 回显：删了谁（id、大小）、释放多少、留了谁及原因（当前会话 / N 天内活动）。

## 落点

- `src/core/config.ts`：`snapshotsDir()`（与 `sessionsDir()` 对称；`git-snapshot.ts` 改用它）。
- `src/core/git-snapshot.ts`：导出 `snapshotInventory()`（每会话 bytes/files/mtime，按大小降序）、
  `pruneSnapshots({ minIdleMs?, all?, session?, keep? })` → `{ removed, freedBytes, kept }`、
  `STALE_SESSION_MS`、`fmtBytes`。`doctor.ts` 的私有统计改用 `snapshotInventory()`。
- `src/serve.ts`：`snapshot { action: size|prune, arg? }`。size → `{ dir, sessions[{id,bytes,files,
  mtimeMs,cwd,topic}], totalBytes }`；prune → `{ dir, current, removed[], freedBytes, kept[] }`；
  解析失败 → `reply(ok=false, error)`。
- `tui/src/app.rs`：`SLASH` 条目、`run_slash` 解析（非 size/prune 开头 → 用法提示）、
  `Pending::Snapshot`、中英文 viewer 回显；`fmt_bytes` 与语言无关的 `idle_label`（`3m/2h/5d`）。
- 文档：README "TUI commands" 列表与 "Serve protocol" 表、`docs/handbook.md` 命令参考
  （`slash_commands_stay_in_sync_with_help_and_docs` 要求三处一致）。

## 测试

- `tests/git-snapshot.test.ts`：`snapshotInventory` 的汇总与排序；`pruneSnapshots` 的四种形式、
  当前会话保护、点名当前会话可删、无匹配与多义报错。
- `tests/serve.test.ts`：`snapshot` 命令 size 的形状；prune 裸/`all`/`<id>`/未知 id 的回复。
- `cargo test`：SLASH / handbook / README 一致性测试覆盖新命令。
