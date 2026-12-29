# 014 · 结构化 Agent 消息协议

2026-12-24 · 已落地（实现与验收见 [路线图验收记录](../../../swarm-roadmap-acceptance.md)） · [设计总览](../2026-12-23-swarm-design.md)

## 决策

Agent 间通讯以结构化消息为主，文本只是 payload 的一种形式。Runtime 负责持久投递、权限感知路由、关联和幂等；允许直接点对点协作，不要求所有内容经过 Coordinator。

消息至少应能表达：request/reply、notification、proposal、decision、context reference 和 acknowledgement。每条消息包含稳定 ID、类型、发送方、接收方或组、Swarm/任务关联、关联事件或回复链、优先级、创建与过期时间、交付状态及 payload。消息正文与可查询的索引元数据分离，大 payload 通过 artifact/context reference 引用。

消息不等同于状态变更。需要修改任务图、权限、预算、成员归属或集成状态的消息只能产生提议，最终状态仍由 Runtime 的事务校验提交。敏感消息遵循成员授权和 Swarm 数据隔离，不能通过直接通信绕过权限。

## 验收场景

- Worker 请求接口决策后，Coordinator 或指定成员可以明确回复，双方能按关联 ID 找到完整链路。
- 同一消息重复投递不会重复执行副作用；发送方能区分已接收、已处理、已拒绝和已过期。
- 成员可以直接共享接口契约，但无权借消息直接扩大目录、工具或预算授权。
- 离线成员的允许消息持久排队，过期或撤销的消息不会在恢复后误执行。

精确 schema、组播/广播语义、顺序保证、背压、加密和跨 Runtime 传输另行设计。
