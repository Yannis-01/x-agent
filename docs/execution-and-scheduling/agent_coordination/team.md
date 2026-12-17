# 3.1.6 详细设计 — Agent协同插件 · Agent Team（团队）子模块

> 本文是 Agent Team（团队）子模块设计的索引。设计正文按主题拆分在 [team/](team/) 目录下，各章编号沿用拆分前的设计文档（§3.1.6.1～§3.1.6.11）。修改团队相关代码时，同步修改对应的章节文件。
> 文档元信息（变更类型、创建日期、v2 修订、关联文档、约束、文档定位）与实现状态随正文放在 [方案概述与实现策略](team/01-overview.md)；未落地能力清单见 [配置](team/17-config.md)「8. 待落地清单」。

## 阅读顺序

| 主题 | 文件 | 原文章节 |
|---|---|---|
| 方案概述、整体实现策略与实现要点 | [方案概述与实现策略](team/01-overview.md) | 3.1.6.1（含文档元信息与实现状态） |
| 异步运行时、错误处理、成员执行形态、邮箱并发写选型 | [关键技术选型](team/02-technology-selection.md) | 3.1.6.2 |
| 团队创建与成员派生、委托 leader 审批、优雅关闭与强制终止 | [团队创建、审批委托与优雅关闭](team/03-team-lifecycle.md) | 3.1.6.3「1」～「3」 |
| 成员执行与轮次边界、团队回收三时机 | [成员执行轮次与团队回收](team/04-member-runs-and-reclaim.md) | 3.1.6.3「3.2」～「4」 |
| 阶段心跳、分级超时、缓冲期交叉验证、存活事实落点 | [心跳与存活判定](team/05-liveness-and-heartbeat.md) | 3.1.6.3「4.1」 |
| 消息箱投递、成员空闲汇报、leader 行为控制 | [成员通信、空闲汇报与 leader 行为控制](team/06-mailbox-and-leader.md) | 3.1.6.3「4.2」～「5.2」 |
| 错误类型映射与异常清单 | [异常场景](team/07-exceptions.md) | 3.1.6.3「6」 |
| 插件工程结构树（crate/模块布局） | [插件工程结构树](team/08-project-structure.md) | 3.1.6.4「1」 |
| 聚合结构、AgentTeam trait、关键数据结构 | [核心 trait 设计与关键数据结构](team/09-core-trait-design.md) | 3.1.6.4「2」 |
| 上游依赖服务槽清单、跨模块服务调用图 | [上游依赖服务槽与跨模块调用](team/10-service-slot-dependencies.md) | 3.1.6.4「3」～「4」 |
| 存储模型、团队档案 JSON、成员消息箱、SDK 契约 | [数据模型](team/11-data-model.md) | 3.1.6.5 |
| 六层内部 trait、5 个团队 REST 接口 | [接口设计（内部 trait 与对外 REST）](team/12-interfaces.md) | 3.1.6.6「1」～「2」 |
| 13 类 SSE 事件、与 SSE/HTTP 的对应关系 | [SSE 事件与映射](team/13-events-and-sse.md) | 3.1.6.6「3」～「4」 |
| 记录分工、观测点、日志、遥测、指标、上报通道 | [可观测](team/14-observability.md) | 3.1.6.7 |
| DFX | [DFX](team/15-dfx.md) | 3.1.6.8 |
| 会话持久化、文件写入、接口规格、内部逻辑兼容 | [资产兼容](team/16-compatibility.md) | 3.1.6.9 |
| 能力开关、团队行为参数、派生配额、通知预算 | [配置](team/17-config.md) | 3.1.6.10 |
| 上游服务依赖总览与逐项说明 | [外部依赖（依赖总览与详细说明）](team/18-external-dependencies.md) | 3.1.6.11「1」～「2」 |
| 上游方法返回值引用的数据结构（Task、工具、权限、会话、成员运行） | [上游依赖的数据结构](team/19-upstream-data-structures.md) | 3.1.6.11「3」 |
| 分屏成员后端（tmux / iTerm2）的完整设计、分批交付与当前状态 | [分屏成员后端](team/20-split-pane-backend.md) | 3.1.6.12（新增） |

## 按章节查找

| 章节 | 所在文件 |
|---|---|
| 3.1.6.1 方案概述 | [01-overview.md](team/01-overview.md) |
| 3.1.6.2 关键技术选型 | [02-technology-selection.md](team/02-technology-selection.md) |
| 3.1.6.3 关键实现逻辑（「1」～「3」生命周期） | [03-team-lifecycle.md](team/03-team-lifecycle.md) |
| 3.1.6.3 关键实现逻辑（「3.2」～「4」执行与回收） | [04-member-runs-and-reclaim.md](team/04-member-runs-and-reclaim.md) |
| 3.1.6.3 关键实现逻辑（「4.1」存活判定） | [05-liveness-and-heartbeat.md](team/05-liveness-and-heartbeat.md) |
| 3.1.6.3 关键实现逻辑（「4.2」～「5.2」通信与 leader） | [06-mailbox-and-leader.md](team/06-mailbox-and-leader.md) |
| 3.1.6.3 关键实现逻辑（「6」异常场景） | [07-exceptions.md](team/07-exceptions.md) |
| 3.1.6.4 类或组件设计（「1」工程结构树） | [08-project-structure.md](team/08-project-structure.md) |
| 3.1.6.4 类或组件设计（「2」trait 与数据结构） | [09-core-trait-design.md](team/09-core-trait-design.md) |
| 3.1.6.4 类或组件设计（「3」～「4」依赖与调用） | [10-service-slot-dependencies.md](team/10-service-slot-dependencies.md) |
| 3.1.6.5 数据模型设计 | [11-data-model.md](team/11-data-model.md) |
| 3.1.6.6 接口设计（「1」～「2」） | [12-interfaces.md](team/12-interfaces.md) |
| 3.1.6.6 接口设计（「3」～「4」事件与映射） | [13-events-and-sse.md](team/13-events-and-sse.md) |
| 3.1.6.7 可观测设计 | [14-observability.md](team/14-observability.md) |
| 3.1.6.8 DFX 设计 | [15-dfx.md](team/15-dfx.md) |
| 3.1.6.9 资产兼容 | [16-compatibility.md](team/16-compatibility.md) |
| 3.1.6.10 配置设计 | [17-config.md](team/17-config.md) |
| 3.1.6.11 外部依赖（「1」～「2」） | [18-external-dependencies.md](team/18-external-dependencies.md) |
| 3.1.6.11 外部依赖（「3」数据结构） | [19-upstream-data-structures.md](team/19-upstream-data-structures.md) |
