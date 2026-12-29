# 015 · 统一 CLI、TUI 与 Agent 控制接口

2026-12-24 · 已落地（实现与验收见 [路线图验收记录](../../../swarm-roadmap-acceptance.md)） · [设计总览](../2026-12-23-swarm-design.md)

## 决策

CLI、TUI 和 Agent tools 都是 Runtime 的一等客户端，共用同一套协议、状态模型、鉴权和审计逻辑。Swarm 状态属于 Runtime，不属于创建它的窗口或客户端。

- CLI 支持脚本化创建、查询和控制。
- TUI 提供实时团队/任务观察、审批和人工介入体验。
- Agent tools 允许 Coordinator 和授权成员提出任务图变更、派工请求、消息及其他获准操作；Runtime 对调用身份和授权范围做最终校验。
- 客户端断线、重启或替换不影响 Swarm 执行和持久状态。
- 协议预留 ACP 及未来客户端接入，不让每个界面重新实现协调逻辑。

## 验收场景

- CLI 创建的 Swarm 可在 TUI 中观察和控制，反向操作同样可见。
- 无授权的 Agent tool 调用由 Runtime 拒绝并产生审计记录。
- TUI 断开期间 Swarm 继续运行，重新连接可恢复状态并追赶事件。
- 人类和 Agent 对同一 Swarm 的并发控制操作经过 Runtime 的一致性检查。

协议传输方式、CLI 命令树、TUI 布局、具体工具清单及 ACP 接入范围另行设计。
