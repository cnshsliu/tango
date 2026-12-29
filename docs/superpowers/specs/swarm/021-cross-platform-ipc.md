# 021 · 跨平台原生 IPC 与统一协议

2026-12-24 · 已落地（实现与验收见 [路线图验收记录](../../../swarm-roadmap-acceptance.md)） · [设计总览](../2026-12-23-swarm-design.md)

## 决策

Swarm 将 macOS、Linux 和 Windows 作为第一类平台。CLI、TUI、Agent tools 和 Runtime 使用同一个传输无关的 JSONL/RPC 应用协议，通过跨平台 IPC 抽象通信：

- macOS / Linux：Unix-domain socket。
- Windows：Windows named pipe。

协议语义（请求、响应、事件流、版本协商、错误和取消）不得绑定某一操作系统传输。Runtime 同时使用 OS 原生 ACL/文件权限和自身身份/授权校验；IPC 本地可达不等于调用获权。未来新增经过认证的网络 transport 时，复用应用层协议，不让远程 Worker 直接接触 SQLite。

设计与实现必须避免只替换 socket 的跨平台表象：Runtime 启停、子进程树管理、文件锁、路径、权限、优雅关机及 SQLite 生命周期都使用明确的跨平台抽象。CI 要构建并运行适用测试于 macOS、Linux、Windows。

## 验收场景

- 同一套协议契约测试在三种平台的 IPC 实现上通过。
- 多客户端可同时连接；Runtime 重启后客户端可以重新连接并按事件游标追赶。
- 未授权的本地进程不能仅凭连接成功调用敏感操作。
- Worker 取消、暂停和 Runtime 关闭在各平台能清理其受管理的进程树，不留下隐形写者。
- 路径、文件权限和并发锁测试覆盖各平台差异；不以 Unix 专属行为作为 Windows 的安全保证。

IPC crate/版本、socket/pipe 命名与生命周期、Windows ACL 配置、帧大小/背压、协议版本策略及网络 transport 认证方案另行设计。
