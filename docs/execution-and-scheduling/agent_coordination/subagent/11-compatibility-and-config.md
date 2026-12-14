# Agent协同 · 子代理设计：资产兼容与配置

> 本文是 [Agent协同 · 子代理（Subagent）设计](../subagent.md) 的一部分，包含原设计文档的第 3.1.6.9、3.1.6.10 节。各章内容原样保留，章节编号沿用拆分前的设计文档。

## 3.1.6.9 资产兼容

本章节描述子代理子模块 Rust 重构对现有资产的兼容性影响。重构核心约束是"保证当前已提供的子代理相关功能保持不变"。

### 1. 会话持久化兼容

描述重构后是否会改变现有会话相关资产的持久化形态——子代理任务记录、会话记录（恢复候选来源）等资产是纯内存还是落盘、落盘格式是否变化。

**结论**：**新增两类持久化资产**：子会话（每个子代理一个会话，`parent_id` 指向父会话，转录沿用既有
`projects/<净化目录>/<session_id>.jsonl` 格式）与**跨重启派发台账**
（`{session_data_dir(父会话)}/subagents/agent-<id>.ledger.json`，与子代理元数据、转录同一个 `subagents/`
目录；每个父会话最多保留 20 条终态记录，写盘后从内存删除）。恢复候选来自该台账，进程重启后仍能列出进程中断
（`process_crashed`）的记录并续命；被淘汰的标识按 `SessionRecordMissing` 拒绝。父会话转录**不新增**子代理
自造的 `task.notification` 记录。父会话删除不自动级联子会话；导出默认不含子代理。

### 2. 文件写入兼容

描述重构后是否会改变现有文件写入资产的格式和写入方式——代理定义（.md/.json）的字段结构、会话记录的格式是否变化；写盘触发时机是否变化。

**结论**：既有格式不变，**新增**子会话转录文件；父会话转录新增通知记录条目（沿用追加写与既有字段）。
不新增 sidecar 文件，不改变主会话转录格式与写盘时机。

### 3. 接口规格兼容

描述重构后是否会改变现有对外暴露的接口规格——2 个恢复 HTTP API 的 URL/Method/入参/出参/鉴权、5 类 SSE 事件的 payload 字段、Control 通道方法的入参出参是否变化。

**结论**：**按既有规格对齐**。恢复接口的 URL/Method/入参/出参以 `core-openapi` 的
`session.subagent_recovery_list` / `session.resumeSubagent` 为准（`agentIds` → `RecoveryPipelineResult`），
本设计原稿的 `candidateIds`/`results`/`taskId` 字段属误写，已修正；SSE 事件族与 Control 通道的名称/语义不变。
这两个路由与 5 类 SSE 事件**本轮未落地**（实现设计 N1/N2）；落地时由 http-server/SDK 交付单元注册路由、
由 bootstrap 补 `EventMapping`，并复用 `plugin-http` 错误信封。域侧能力与领域类型已可用。

### 4. 内部逻辑变化

描述重构后子代理内部逻辑是否有行为变化——路由优先级、定义来源优先级、模型优先级、隔离优先级、同步后台优先级、权限提示优先级、派发门控阈值、状态机、通知去重与预算、恢复分类等逻辑是否变化。

**结论**：功能行为兼容。有四类非破坏性变化需关注：

1. **调用链路变化**：工具注册与执行从“直接调用工具模块”变为 `ToolRuntimeService` 的
   `register/prepare/invoke`；运行从“子代理自建循环”变为委托 `AgentRuntimeService`；子会话创建走
   `SessionService`/`SessionForkService`。对消费方透明（`Subagent` trait 签名不变），但需验证跨插件服务调用稳定性。
2. **会话模型变化**：子代理 = 子会话（普通子代理 `session_id = agent_id`，fork 子代理用 fork 返回的会话 ID），
   **新增**会话类持久化资产（子会话转录），不再使用 `subagents/agent-*.jsonl` 侧链文件；任务登记经
   `TaskRuntimePort`（映射到任务注册表，服务是必需依赖，不存在降级），恢复改为对子会话 `run_agent`。
3. **错误对象形态变化**：抛 Error 对象 → 返回 `AgentCoordinationError` 结构化枚举；内部按 `AgentError`/
   `SessionError`/`ForkError` 分类映射。依赖 Error 的 `message`/`stack` 属性的消费方需适配。
4. **日志输出通道变化**（原日志模块 → 可观测模块 API）：日志内容和级别一致，输出通道变更。

### 5. TUI 影响兼容

描述重构后对 TUI 的影响——TUI 消费子代理模块的哪些能力、消费方式是否有变化。

TUI 当前消费子代理模块的方式：
- **子代理面板**：通过 SSE 事件感知子代理开始/进度/完成、通过恢复接口查询/执行恢复
- **事件订阅**：通过 SSE 事件族感知子代理状态变化

**结论**：TUI 完全兼容。重构后 TUI 消费子代理模块的方式（HTTP API / SSE 事件 / Control 通道）和接口规格均不变，TUI 侧无需适配。

### 6. 兼容性总结

| 维度 | 兼容性 | 风险等级 |
|---|---|---|
| 会话持久化 | 新增子会话与通知记录，格式向后兼容 | 低风险 |
| 文件写入 | 既有格式不变，新增子会话转录与通知记录 | 低风险 |
| 接口规格 | 按既有 openapi 对齐（原稿字段有误） | 中风险 |
| 内部逻辑 | 功能兼容；后台/事件/定义能力后置 | 中风险 |
| TUI 影响 | 基本兼容；子会话事件路由需按 §2.3 TODO 确认 | 中风险 |

**整体结论**：本次修订以“复用 v2 会话/运行/工具契约”为核心：子代理成为**子会话**上的独立运行，
任务登记经 `TaskRuntimePort`，工具经 Tool Runtime，恢复接口按既有 openapi 实现。主要风险集中在
子会话资产的新增与治理（列表/导出/删除级联）以及 `fork_session` 当前仍是桩实现，需通过集成测试验证。

---

## 3.1.6.10 配置设计

| 配置项名称 | 类别 | 含义 | 取值范围 | 默认值 | 生效方式 | 影响范围 | 备注 |
|---|---|---|---|---|---|---|---|
| CODEAGENT_MAX_NESTED_AGENT_DEPTH | 环境变量（配额） | 嵌套子代理最大深度 | 有效正整数 | 5 | 启动时读取 | 子代理 | 超限拒绝启动，返回当前深度与上限；非有效正整数回退默认 |
| CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION | 环境变量（配额） | 单会话并发子代理上限 | 有效正整数 | 10 | 启动时读取 | 子代理 | 超限拒绝启动，返回当前运行数与上限；非有效正整数回退默认 |
| CODEAGENT3_DISABLE_BACKGROUND_TASKS | 环境变量（开关） | 整体禁用后台，强制同步 | 布尔 | 关闭 | 启动时读取 | 子代理 | 置位后后台不可用，一律同步；不提示转后台，不执行自动后台 |
| CODEAGENT_MAX_PARALLEL_TOOL_CALLS | 环境变量（配额，**本模块不读**） | 单次并行工具调用上限 | 有效正整数 | 10 | 不在本模块生效（归 `ToolRuntimeService::execution_mode` / 宿主调度） | 工具运行时 | 保留为兼容契约；本模块不读取，读到也无处生效（裁决 6） |

> 以上环境变量名属**兼容契约**：必须保留、可追加、不可改名或改变语义；未配置时使用默认值，不按无上限处理。
> `GateSettings::from_env` 实际读**三个**：`CODEAGENT_MAX_NESTED_AGENT_DEPTH`、
> `CODEAGENT_MAX_RUNNING_SUBAGENTS_PER_SESSION`、`CODEAGENT3_DISABLE_BACKGROUND_TASKS`（非法值回退默认并记 WARN）；
> `CODEAGENT_MAX_PARALLEL_TOOL_CALLS` **故意不读**——并行度归 `ToolRuntimeService::execution_mode`/宿主调度，
> 读了也无处生效（裁决 6）。该变量仍留在清单里，是有意的取舍，不是遗漏。

### 其他固定阈值（非环境变量配置，编译期/运行期常量）

| 配置项名称 | 类别 | 含义 | 默认值 | 备注 |
|---|---|---|---|---|
| INHERIT_FORK_MAX_TURNS | 常量 | 继承型子代理最大轮次 | 200 | 防止无限循环 |
| SYNC_HINT_MS | 常量 | 同步转后台提示阈值 | 2000ms | 约2秒；界面支持才提示，不强制切换 |
| NOTIFICATION_BUDGET | 常量 | 每轮通知预算 | 5条/32000字符 | 硬上限 200条/160000字符 |
| RESULT_MAX_CHARS | 常量 | 单次通知结果上限 | 8000字符 | 上限 32000；超长截断保留尾部 |

---

