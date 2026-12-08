# 3.1.6 详细设计 — Agent协同插件 · 子代理（Subagent）子模块

> 本文是子代理（Subagent）子模块设计的索引。设计正文按主题拆分在 [subagent/](subagent/) 目录下，各章编号沿用拆分前的设计文档（§3.1.6.1～§3.1.6.12）。修改子代理相关代码时，同步修改对应的章节文件。
> 文档元信息（变更类型、创建日期、关联文档、约束、文档定位）与实现状态随正文放在 [方案概述与实现策略](subagent/01-overview.md)；逐项落地状态与待办见 [实现状态与 TODO](subagent/14-status-and-todo.md)。

## 阅读顺序

| 主题 | 文件 | 原文章节 |
|---|---|---|
| 方案概述、整体实现策略与实现要点 | [方案概述与实现策略](subagent/01-overview.md) | 3.1.6.1（含文档元信息与实现状态） |
| 异步运行时、错误处理、执行形态选型对比 | [关键技术选型](subagent/02-technology-selection.md) | 3.1.6.2 |
| 派发主流程、后台登记、继承型 fork、中断恢复流程图 | [核心流程图](subagent/03-flowcharts.md) | 3.1.6.3「1」～「4」 |
| 后台/同步/fork 时序图、续命与恢复重建、异常场景 | [核心时序图与异常场景](subagent/04-sequences.md) | 3.1.6.3「5.1」～「7」 |
| 子模块结构树、聚合物、Subagent trait 与关键数据结构 | [类或组件设计（结构树与核心 trait）](subagent/05-components.md) | 3.1.6.4「1」～「2」 |
| 上游依赖 trait 清单、跨模块调用关系 | [上游依赖 trait 与跨模块调用](subagent/06-component-dependencies.md) | 3.1.6.4「3」～「4」 |
| 存储模型、内存状态、文件格式、SDK 契约、恢复记录 | [数据模型](subagent/07-data-model.md) | 3.1.6.5 |
| 内部 trait 契约、SDK HTTP API 恢复接口 | [接口设计（内部 trait 与对外 API）](subagent/08-interfaces.md) | 3.1.6.6「1」～「2」 |
| 5 类 SSE 事件、Control 通道 | [SSE 事件与 Control 通道](subagent/09-events-and-control.md) | 3.1.6.6「3」～「4」 |
| 可观测设计与 DFX | [可观测与 DFX](subagent/10-observability-and-dfx.md) | 3.1.6.7、3.1.6.8 |
| 会话/文件/接口兼容、配置项 | [资产兼容与配置](subagent/11-compatibility-and-config.md) | 3.1.6.9、3.1.6.10 |
| 上游服务依赖总览与逐项说明 | [外部依赖（依赖总览与详细说明）](subagent/12-external-dependencies.md) | 3.1.6.11「1」～「2」 |
| 上游方法返回值引用的数据结构 | [上游依赖的数据结构](subagent/13-upstream-data-structures.md) | 3.1.6.11「3」 |
| 落地状态清单与剩余 TODO | [实现状态与 TODO](subagent/14-status-and-todo.md) | 3.1.6.12 |

## 按章节查找

| 章节 | 所在文件 |
|---|---|
| 3.1.6.1 方案概述 | [01-overview.md](subagent/01-overview.md) |
| 3.1.6.2 关键技术选型 | [02-technology-selection.md](subagent/02-technology-selection.md) |
| 3.1.6.3 关键实现逻辑（「1」～「4」流程图） | [03-flowcharts.md](subagent/03-flowcharts.md) |
| 3.1.6.3 关键实现逻辑（「5」～「7」时序图与异常） | [04-sequences.md](subagent/04-sequences.md) |
| 3.1.6.4 类或组件设计（「1」～「2」） | [05-components.md](subagent/05-components.md) |
| 3.1.6.4 类或组件设计（「3」～「4」依赖与调用） | [06-component-dependencies.md](subagent/06-component-dependencies.md) |
| 3.1.6.5 数据模型设计 | [07-data-model.md](subagent/07-data-model.md) |
| 3.1.6.6 接口设计（「1」～「2」） | [08-interfaces.md](subagent/08-interfaces.md) |
| 3.1.6.6 接口设计（「3」～「4」SSE 与 Control） | [09-events-and-control.md](subagent/09-events-and-control.md) |
| 3.1.6.7 可观测设计、3.1.6.8 DFX 设计 | [10-observability-and-dfx.md](subagent/10-observability-and-dfx.md) |
| 3.1.6.9 资产兼容、3.1.6.10 配置设计 | [11-compatibility-and-config.md](subagent/11-compatibility-and-config.md) |
| 3.1.6.11 外部依赖（「1」～「2」） | [12-external-dependencies.md](subagent/12-external-dependencies.md) |
| 3.1.6.11 外部依赖（「3」数据结构） | [13-upstream-data-structures.md](subagent/13-upstream-data-structures.md) |
| 3.1.6.12 实现状态与 TODO | [14-status-and-todo.md](subagent/14-status-and-todo.md) |
