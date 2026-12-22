# Goal 目标闭环 详细设计

> 本设计描述 goal（目标闭环）在 Core 中的工程落地：execution-plans 插件里的一个能力，加上 Runtime 为支撑"跨 Run 的自动续推"需要补齐的通用扩展能力。
>
> **行为规格**以设计仓的[目标闭环（Goal）需求规格](../../../CodeAgentDesign/system_spec/内核/执行与调度/内置循环编排/系统设计-内核-执行与调度-内置循环编排-goal.md)为准（下称"规格"）。本文不重复规格里的用例与状态表，只回答：交付什么、代码放哪、契约长什么样、Runtime 改什么、怎么验证。
>
> 编号约定：`D-nn` 是已定的决定，`Q-nn` 是确认过的事项（原有 20 项待确认问题，结论都已写回章节），`S-nn` 是与规格不一致或做了补充的地方。修改 goal 或相关 Runtime 代码时，同步修改本文对应章节。

## 设计原则

1. **goal 依赖 Runtime，Runtime 不感知 goal。** goal 只使用 Runtime 的契约类型、服务接口和事件。Runtime 新增的能力都是通用合同，命名和语义不出现 goal。
2. **goal 轮等于一次 Run。** 模型不再调用工具即一轮结束；续推是以一条新输入开启下一次 Run。
3. **不绕过队列。** 续推经 Runtime 正常受理，有独立的 Run 标识、提交标识和取消令牌。
4. **单一事实源。** goal 状态只存在于会话元数据。插件内存里只有进程内的辅助状态。

## 目录

1. [范围与决定](#1-范围与决定)
2. [Runtime 扩展能力](#2-runtime-扩展能力)
3. [Runtime 结算流程](#3-runtime-结算流程)
4. [续推时序](#4-续推时序)
5. [goal 状态](#5-goal-状态)
6. [用量与预算](#6-用量与预算)
7. [评估与暂停验证](#7-评估与暂停验证)
8. [工具](#8-工具)
9. [命令与 HTTP](#9-命令与-http)
10. [插件结构](#10-插件结构)
11. [验证与实施](#11-验证与实施)
12. [附录](#附录)

待确认的事项原有 20 项，已全部确认。结论写回了各自的章节，汇总表见 11.9 节。下面三处的结论改变了设计，实现时需要留意：

| 编号 | 结论 |
|---|---|
| Q-01 | goal 的插件标识是 `execution_plans`。代码放在自己的目录里，作为 execution-plans 这个 crate 的一部分 |
| Q-10 | Run 失败或因停止原因结束时，目标转为暂停，与规格一致 |
| Q-18 | `pre/context` 按 waterfall 设计。goal 在收到的工具名单上做删减，其他插件的修改都保留 |
| 复查 | 设计写成后做了一次独立复查。复查发现的 9 处问题已经改进各章；另外确认了两项：所有 goal 轮（包括第一轮）都向模型发送同一种续推消息，目标文本始终包装在标签里（4.3 节）；无人值守模式轮数用完时的返回值随 N3 延后（Q-03） |

## 1 范围与决定

### 1.1 要解决的问题

用户给出一个较大的目标后，希望助手持续迭代到目标真正达成，而不是做一轮就停。规格已经定义了"目标对象 + 续推驱动 + 小模型评估"三层结构，以及四类入口：`/goal` 命令、目标工具、`POST /session/{sessionID}/goal` 接口、无人值守模式。

本仓的现状：

| 已有 | 位置 | 状态 |
|---|---|---|
| `ThreadGoal` / `ThreadGoalStatus` / `GoalCheckpointPolicy` / `PendingGoalReplacement` / `GoalLatestEvaluation` | 契约仓 `context-management-external-contracts`（经本地 `context-management-contracts` 再导出，`crates/core/contracts/context-management-contracts/src/session/mod.rs:4`） | 类型已定义，含两个熔断计数 |
| 转录条目类型 `thread-goal`、`pending-goal-replacement` | `session-management` | 只有类型与磁盘标签；读取旧条目时投影为元数据键 `("legacy","thread_goal")`（`session_meta/projection.rs:193-199`）。本仓没有写入方 |
| 会话元数据的读写 | `session-management` 的 `SessionMetaService`（服务名 `codeagent.context.session-meta`） | 可用；键为 `(plugin_name, name)`，值是任意 JSON |
| `POST /session/{sessionID}/goal` 的请求与响应类型 | 契约仓 `core-wire`（`GoalActionRequest`、`ThreadGoalValue`） | 类型已登记，无处理函数 |
| goal 相关的 HTTP 错误码 | `crates/common/plugin-http/src/api_error.rs:45-51` | 已定义 7 个（见 第 9 章） |
| 小模型角色解析 | `model-selection` 的 `ModelRole` / `resolve_role` | 可用 |
| Runtime 的排队队列、`RunReport`、Turn 级 waterfall | `agent-runtime` v2 | 可用 |

**没有任何行为代码**：没有状态机、没有续推、没有评估器、没有目标工具、没有命令处理。

### 1.2 目标

| # | 目标 |
|---|---|
| G1 | 在 execution-plans 插件里实现 goal：状态机、持久化、预算核算、续推决策、评估器、暂停验证器、两个模型工具 |
| G2 | 续推由 Runtime 的通用能力承载，Runtime 的代码与契约里不出现 goal |
| G3 | `/goal` 斜杠命令与 `POST /session/{sessionID}/goal` 由 goal 自己注册 |
| G4 | goal 状态随会话持久化；进程重启后目标仍在，但不会无人值守地自动消耗 token |
| G5 | 用户中断、熔断、预算触顶都能可靠地终止续推 |
| G6 | 通过仓内门禁：`check_plugin_boundaries.py`、`check_ssot_layout.py`、`check_test_layout.py` |

### 1.3 非目标

| # | 内容 | 原因 |
|---|---|---|
| N1 | 计划模式到目标的交接（规格 F-GL-09） | 规格写明"尚未接入计划模式入口" |
| N2 | 目标内的并行编排（多方案、评审） | 规格 F-GL-08：由模型在续推轮次里自行使用 Agent 与 Team 工具，goal 层不编排 |
| N3 | `-p` 无人值守模式的三件事：命令行参数接线、轮数用完时返回 `error_max_turns`、该模式下隐藏询问用户和计划模式的工具 | 入口属于 `cli-headless-commands`，本轮不接线；见 第 6 章 的 Q-03 和 N3 的说明 |
| N4 | 评估器带工具或改用主模型 | 规格明确评估器是"控制面检查，不是第二个有工具能力的 agent" |
| N5 | 新增"评估中"的对外状态 | 参考实现的界面上评估期间不区分状态；评估期间对外为 Busy |
| N6 | 一个会话多个目标、跨会话目标 | 规格限定每会话至多一个目标 |
| N7 | 终端界面渲染 | 界面在独立仓；本设计只保证事件与查询接口带齐字段 |
| N8 | 读取 TS 客户端写入的旧目标数据 | 这是全新的产品，不考虑旧数据 |

### 1.4 做了就算失败的事

- **第二份事实源**：goal 对象只存在于会话元数据。插件内存里只有进程内的辅助状态，不复制 goal 对象。
- **Runtime 认识 goal**：`agent-runtime` 的代码和契约里不得出现 goal。Runtime 只知道"有插件想在 Run 结算时决定是否开下一个 Run"。
- **绕过队列**：续推必须走 Runtime 正常的受理与启动流程，有独立的 Run 标识、提交标识和取消令牌。
- **静默续推**：续推消息必须对模型可见、写入会话、带来源标记；不得伪装成用户发言。
- **子代理触发 goal**：子代理会话里不续推，也看不到目标工具。
- **用户中断后自动续推**。
- **评估器计入预算**：评估器与暂停验证器的模型调用不进入 goal 的 token 用量。
- **日志泄密**：不把目标原文、评估器输入、模型响应写进日志。

### 1.5 已定决定

每条决定记为 `D-nn`。后续章节引用这些编号。

| 编号 | 决定 | 放弃的做法与原因 |
|---|---|---|
| D-01 | goal 是 `execution-and-scheduling` 域下 execution-plans 插件的一个能力。插件标识是 `execution_plans`，goal 的代码放在自己的目录里，作为该 crate 的一部分 | 作为 `agent-runtime` 的内部模块：业务逻辑进入 Runtime，违反插件边界 |
| D-02 | 一个 goal 轮等于一次 Run。模型不再调用工具即一轮结束 | 一个 goal 轮等于一个 Turn：粒度太细，模型每调一次工具就算一轮 |
| D-03 | 续推在 Run 结算时决定：Runtime 发布 `RunContinuationWaterfall`，goal 监听并答复 | 在 Loop 内续推：一个 Run 的形状变得不确定，且 Loop 现有的续推 waterfall 语义是"出错后是否重试"，改动会影响所有调用方（对比见 第 4 章 4.5 节） |
| D-04 | goal 与 Runtime 之间只经过契约类型、Cordis 事件和服务槽 | 新增一个注册表服务槽：需要额外的 trait 与清理逻辑；waterfall 是仓内已有的跨插件模式 |
| D-05 | Runtime 为此新增六项通用能力，编号 E1–E6，定义见 第 2 章 | 为 goal 定制接口：违反"Runtime 不感知 goal" |
| D-06 | 续推输入用 `InputOrigin::System` 标记，不使用 `AgentOptions.source` | Runtime 按请求合并实例配置：`source` 也是"请求里声明了的值覆盖、没有声明的沿用"。goal 给续推输入设了 `source` 之后，用户不声明 `source` 的后续请求会沿用 goal 设的值，之后的 Run 都会被认成 goal 发起的 |
| D-07 | 用户中断后 goal 转 `paused`，不续推 | "中断的轮也续推"：Runtime 的 `abort_requested` 不带来源，进程关闭时也中断，自动续推会违背用户意图 |
| D-08 | 重启后恢复 goal 对象并保持其状态；`active` 的目标要等用户的下一条输入才恢复续推 | 重启后立即续推：无人值守地消耗 token |
| D-09 | 模型只有 `get_goal` 和 `update_goal` 两个工具，没有 `create_goal`：目标只能由用户创建。交互式会话里这两个工具始终可见；子代理会话和无人值守会话里不可见 | 让模型也能创建目标：用户没打算用 goal 时，模型可能擅自创建。参考实现同样不向模型提供 `create_goal` |
| D-10 | 预算触顶不停止 Run：转 `budget_limited`，向模型注入一条通知，让模型回复一次后自然结束 | 立即停止：用户读不到"还剩什么没做" |
| D-11 | goal 轮的主模型用量取 `RunReport.usage` | 在 Loop 内按轮切分：一个 goal 轮就是一次 Run，不需要切分 |
| D-12 | goal 对象带 `revision`，每次写入加一；续推决策和工具更新都校验它 | 只靠更新时间：快速连续写入时时间戳可能相同 |
| D-13 | goal 存在会话元数据里，键为 `("goal","thread_goal")` 和 `("goal","pending_goal_replacement")` | 直接追加转录条目：绕过 session-meta 的变更 hook 与投影更新 |
| D-14 | HTTP 路由与斜杠命令由 goal 注册 | 放进 `http-server` 或 `slash-command` 插件：形成插件间依赖，被 `check_plugin_boundaries.py` 拒绝 |
| D-15 | 无人值守模式下续推 Run 的工具名单本轮与普通 Run 相同 | 按 Run 覆盖工具名单需要再改 Loop 的输入契约，随 N3 一起做；见 Q-03 |

### 1.6 goal 对外提供的接口和命令

goal 对外共有五种入口。下表是完整的清单，各项的细节在后面的章节。

| 入口 | 名称 | 谁使用 | 细节 |
|---|---|---|---|
| 斜杠命令 | `/goal`，共 10 种写法 | 在终端前交互的用户 | 9.2 节 |
| HTTP 接口 | `POST /api/v2/session/{sessionID}/goal`，共 6 种操作 | 客户端和脚本 | 9.3 节 |
| 模型工具 | `get_goal`、`update_goal` | 模型 | 第 8 章 |
| 事件 | `session.goal.updated` | 客户端 | 9.4 节 |
| 插件内部的服务 | goal 的业务接口（一个 Cordis 服务） | 本仓内其他插件、界面适配代码 | 9.1 节 |

另有三个入口不在本轮范围内：

| 入口 | 状态 |
|---|---|
| 无人值守模式（命令行参数 `-p` 加上 `/goal`） | 延后，见 N3 和 Q-03 |
| 从计划模式转交为目标 | 规格写明尚未接入，见 N1 |
| 模型工具 `create_goal` | 不提供。目标只能由用户创建，见 D-09 |

**斜杠命令 `/goal` 的 10 种写法**

| 输入 | 作用 |
|---|---|
| `/goal`、`/goal show`、`/goal status` | 查看当前目标。三种写法作用相同 |
| `/goal <目标文本>` | 没有目标或目标已完成时创建目标；已有未完成的目标且文本不同时进入替换确认流程；文本相同时更新现有目标 |
| `/goal --tokens <预算> <目标文本>` | 同上一行，并设置 token 预算 |
| `/goal --confirm <目标文本>` | 确认替换目标 |
| `/goal --confirm --tokens <预算> <目标文本>` | 确认替换目标，并设置预算 |
| `/goal budget <预算>` | 设置或修改预算 |
| `/goal budget clear` | 清除预算 |
| `/goal pause` | 暂停目标 |
| `/goal resume` | 恢复目标 |
| `/goal clear` | 删除目标 |

**HTTP 接口的 6 种操作**

请求方法是 `POST`，路径是 `/api/v2/session/{sessionID}/goal`，请求体里的 `action` 字段选择操作：

| `action` 的取值 | 作用 |
|---|---|
| `show` | 返回当前目标 |
| `set` | 创建目标；已有未完成的目标且文本不同时，按确认流程替换；文本相同时更新现有目标 |
| `budget` | 设置或清除预算 |
| `pause` | 暂停目标 |
| `resume` | 恢复目标 |
| `clear` | 删除目标 |

**斜杠命令和 HTTP 接口的差别**

| 能力 | `/goal` 命令 | HTTP 接口 |
|---|---|---|
| 查看目标 | 有（`/goal`，另有别名 `show`、`status`） | 有（`show`） |
| 创建目标 | 有 | 有（`set`） |
| 设置预算 | 有（`--tokens` 或 `budget`） | 有（`set` 带 `tokenBudget`，或 `budget`） |
| 重新提交相同的目标文本 | 有。属于更新现有目标；不带 `--tokens` 时不改动预算 | 有（`set`）。属于更新现有目标；不带 `tokenBudget` 字段时不改动预算 |
| 暂停、恢复、删除目标 | 有 | 有 |
| 修改目标文本 | 没有专门的写法。提交一个新的目标文本，文本不同时进入替换确认流程 | 没有专门的操作。使用 `set`，文本不同时进入替换确认流程 |
| 确认替换已有目标 | `/goal --confirm <目标文本>` | `set` 请求带上 `confirmed: true` |

两个入口都没有"修改目标文本"的专门操作，修改目标都是通过"提交新目标，然后确认替换"完成的。两个入口的确认方式不同：命令用 `--confirm`，HTTP 用 `confirmed` 字段。HTTP 的 `action` 取值由契约类型 `GoalActionRequestAction` 固定为六种，本设计不新增。

斜杠命令的写法与参考实现（CodeAgent TS 仓）保持一致，见 9.2 节。

### 1.7 与规格不一致的地方

规格有三处与本设计不同，交付时需要回写规格。

| 编号 | 规格原文 | 本设计 | 原因 |
|---|---|---|---|
| S-01 | F-GL-04："每轮完成（含被中断）后……发起下一轮续推" | 用户中断后不续推（D-07） | 与同一规格的 F-GL-06"用户中断……转 `paused`"冲突，且流程图也写"用户中断 → paused"。以 F-GL-06 为准 |
| S-05 | UC-GL-06：用户"再次提交相同内容"后执行替换 | 要求明确表示确认：`/goal` 命令用 `--confirm`，HTTP 用 `confirmed` 字段（见 5.7 节） | 重复提交同一条内容不表示"确认"，误操作的可能更大。参考实现同样要求明确的确认命令 |
| S-06 | 续推提示的内容："目标（作为不可信数据包裹）……"，没有规定第一轮 | 第一轮也发送续推消息，目标文本同样包装（见 4.3 节） | 所有轮次用同一种写法。参考实现从第一轮起就把目标文本作为材料交给模型 |

规格里另有三处只提到、没有给出做法的内容，本设计做了补充，交付时一并回写：

| 编号 | 规格原文 | 本设计的补充 |
|---|---|---|
| S-02 | F-GL-06 没有说明"两次 Run 之间"被中断时目标的状态 | 与 Run 执行期间中断的结果相同：目标转 `paused` |
| S-03 | F-GL-07 提到事件 `session.goal.updated`，契约仓当前版本里没有这个事件 | 新增这个事件，goal 每次写入目标后发布 |
| S-04 | F-GL-02、F-GL-03 把 `create_goal` 列为目标工具之一 | 模型没有这个工具，目标只能由用户创建 |

### 1.8 相关章节

- Runtime 要补的能力： 第 2 章
- 结算流程的改动： 第 3 章
- 续推时序： 第 4 章

## 2 Runtime 扩展能力

### 2.1 原则

goal 可以依赖 Runtime 的契约、服务接口和事件；Runtime 不感知 goal。

因此这一章定义的六项能力都是通用合同。它们的命名和语义只描述"一次 Run 结束后，由插件决定是否以新输入开启下一次 Run"这件事，goal 只是它的第一个使用方。goal 未挂载时，这六项能力不改变 Runtime 的任何行为。

| 编号 | 能力 | 一句话说明 |
|---|---|---|
| E1 | Run 结算后的续推询问 | Run 结算后、取下一条排队输入之前，Runtime 询问插件是否以新输入开启下一次 Run |
| E2 | 结算占位 | 询问期间实例保持占用，不进入空闲 |
| E3 | 输入来源 | 标记一条输入是用户提交的还是插件生成的 |
| E4 | 按 Run 设置限额 | 调用方可以为单次 Run 指定轮数等上限 |
| E5 | Turn 级用量 | Turn 结束时把该 Turn 的用量告知监听器 |
| E6 | 轮间系统通知 | 监听器可以让 Loop 在下一轮开始前写入一条系统消息 |

E1 和 E2 是续推成立的必要条件。E3 让续推消息可识别。E4、E5、E6 服务于预算核算，没有它们预算仍可工作，但精度和体验会下降（见各节）。

### 2.2 E1：Run 结算后的续推询问

#### 2.2.1 定义

在契约仓 `agent-runtime-contracts` 的事件模块（`services/execution_and_scheduling/events.rs`）新增一个 waterfall：

```rust
/// Run 结算后、取队首之前发布；监听器决定是否以新输入开启下一 Run。
waterfall!(
    RunContinuationWaterfall => "agent-runtime/run.continuation",
    RunContinuationInput, RunContinuation
);

/// Runtime 交给监听器的事实，是结算时刻的快照。
pub struct RunContinuationInput {
    pub session_id: SessionId,
    /// 刚结束的 Run。
    pub run_id: RunId,
    pub agent_context: AgentContext,
    pub report: RunReport,
    /// 这次 Run 结束前是否收到过中止请求。
    pub abort_requested: bool,
    /// 结算时刻还在排队的输入数。它不为零时 Runtime 不会执行续推。
    pub queued_inputs: usize,
    /// 这次 Run 的第一条消息在会话里的标识；没有会话服务时为空。
    /// 监听器用它从会话读取这次 Run 的消息。
    pub first_message_id: Option<MessageId>,
}

/// 监听器的决定。
pub enum RunContinuation {
    /// 不开启下一 Run。
    Stop,
    /// 以这条输入开启下一 Run。Runtime 持锁后复核队列与中断标记。
    Continue {
        prompt: Prompt,
        meta: BTreeMap<String, Value>,
        /// 下一 Run 的限额；未设置的上限不生效（E4）。
        limits: LoopLimits,
    },
}
```

同一个模块里已有 `LoopContinuationWaterfall`（事件名 `agent-runtime/loop.continuation`，`events.rs:144-147`）。两者名字相近但层级不同：

| | `LoopContinuationWaterfall` | `RunContinuationWaterfall` |
|---|---|---|
| 触发时机 | 一个 Turn 出错之后 | 一次 Run 结算之后 |
| 问的问题 | 这个出错的 Turn 是否重试 | 是否以新输入开启下一次 Run |
| 发布方 | Loop 引擎 | Runtime 的 worker |
| 输出 | `Continuation { is_continue, source, reason }` | `RunContinuation` |

`abort_requested` 需要单独携带：`RunReport` 里没有这个字段，它只存在于 Runtime 的活动 Run 和提交报告（`SubmissionReport`）上。

#### 2.2.2 Runtime 的行为

`settle_run` 在写入终态之后、取下一条排队输入之前发布这个 waterfall。完整流程见 第 3 章。

监听器返回 `Continue` 后，Runtime 仍然可能在复核时放弃续推。放弃的条件：

- 询问期间有新的输入入队。
- 询问期间收到了中止请求。
- 实例正在关闭，或已经出现故障。
- waterfall 自身返回错误。此时按 `Stop` 处理。

#### 2.2.3 没有监听器时

`Context::event_listeners()` 返回已登记的监听器元数据，其中带事件名。Runtime 在加锁时查询是否存在事件名为 `agent-runtime/run.continuation` 的监听器：

- 不存在：不进入占位（E2），不发布 waterfall，结算流程与现在完全相同。
- 存在：进入占位并发布。

这一步查询是同步的，所以没有 goal 的部署不会多出任何异步调度。

#### 2.2.4 多个监听器

waterfall 的语义是链式调用：每个监听器可以把参数交给下一个，也可以直接给出结果。本轮只有 goal 一个监听器。如果将来出现第二个，先给出 `Continue` 或 `Stop` 的监听器决定结果。

#### 2.2.5 契约的附带改动

`AgentCompleted`（事件 `agent-runtime/agent.completed` 的载荷）增加两个字段：

```rust
pub struct AgentCompleted {
    // ……现有字段……
    /// 这次 Run 的用量。
    pub usage: UsageSummary,
    /// 这次 Run 的输入来源。
    pub input_origin: InputOrigin,
}
```

`RunReport` 已有 `usage`。增加这两个字段是为了让只订阅事件的客户端（例如界面）不必再查询一次。两个字段都带 `#[serde(default)]`。

### 2.3 E2：结算占位

#### 2.3.1 为什么需要

`settle_run` 现在是一次加锁、在锁内完成全部结算。发布 waterfall 时不能持有实例锁，原因有两条：

- 监听器可能需要异步等待（goal 的评估器要调用模型），而实例锁是标准库的互斥锁，不能跨异步等待持有。
- 监听器可能回头调用 Runtime 的接口（例如查询状态）。持锁发布会造成死锁。

放锁之后、重新加锁之前，如果实例的"活动 Run"槽位是空的，会产生三个问题：

| 问题 | 表现 |
|---|---|
| 空闲瞬间 | 对外状态短暂变为空闲，客户端看到"忙 → 闲 → 忙"的闪烁 |
| 中止失败 | 评估期间用户按中断，`request_abort` 发现没有活动 Run，返回 `NotRunning` |
| 抢占槽位 | 新到的输入直接启动一个 Run，与即将产生的续推冲突 |

#### 2.3.2 定义

`RunStage` 是 Runtime 内部的活动 Run 阶段（`agent-runtime/src/v2/runtime/instance.rs:20-24`），现有 `Pending`、`Running`、`Finishing` 三个值。新增第四个：

```rust
pub(super) enum RunStage {
    Pending,
    Running,
    Finishing,
    /// 终态已交付，正在询问插件是否续推；槽位保持占用。
    Continuing,
}
```

`Continuing` 不是一个对外状态。实例的对外状态在这段时间保持 Busy。

#### 2.3.3 占位期间各入口的行为

| 入口 | 行为 | 依据 |
|---|---|---|
| 提交输入 | 入队，不启动新 Run | `accept_input` 在活动槽非空时走排队分支（`instance.rs:318`） |
| 中止 | 标记 `abort_requested`，取消租约令牌，返回 `Accepted` | 需要新增 `Continuing` 分支 |
| 查询状态 | Busy | 活动槽非空 |
| 等待刚结算的那条输入 | 正常返回 | 终态在进入占位之前已经写入 |
| 开始关闭 | 续推在复核时被放弃 | 见 第 3 章 3.5 节 |
| 等待实例空闲 | 继续等待 | 活动槽非空 |

#### 2.3.4 本节的决定

| 编号 | 决定 |
|---|---|
| D-16 | 占位通过 `RunStage::Continuing` 实现，不新增对外状态 |

### 2.4 E3：输入来源

#### 2.4.1 定义

```rust
/// 一条输入的来源。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputOrigin {
    /// 用户提交的输入。
    User,
    /// 插件生成的输入。
    System { plugin: String, kind: String },
}
```

`LoopInput` 增加字段 `origin: InputOrigin`。`LoopInput` 不是序列化类型，新字段没有默认值，所有构造点都要补上。

#### 2.4.2 Loop 如何使用

Loop 在轮次循环开始前把本次 Run 的用户输入写入会话（`session_append_invoke.rs:22-43`）。对 `System` 来源的输入，写入的消息按下面的方式标记，与现有的中断说明（同文件 `interruption_message`，`synthesized = true`，`meta["agentInterrupted"] = "user"`）是同一个约定：

| 字段 | `User` 来源 | `System` 来源 |
|---|---|---|
| `role` | `User` | `User` |
| `synthesized` | `false` | `true` |
| `meta` | 空 | 三个固定的键：`inputOrigin`（值是 `system`）、`inputPlugin`（生成这条输入的插件）、`inputKind`（插件自己定义的类别） |

角色仍然用 `User`：组装模型请求时它作为用户消息发送，模型能看到它。`synthesized` 和 `meta` 供客户端与导出工具识别。

续推决定里的 `meta` 只用来告诉 Runtime 这条输入的来源：Runtime 从中读取 `inputPlugin` 和 `inputKind` 两个键，填进下一 Run 输入的来源（`InputOrigin::System { plugin, kind }`）；Loop 写入会话时按上表写出三个键。`inputOrigin` 由 Loop 自己填写，续推决定的 `meta` 里没有它。续推决定的 `meta` 里其余的键不写入会话。

#### 2.4.3 本节的决定

| 编号 | 决定 |
|---|---|
| D-17 | `InputOrigin` 加在 `LoopInput` 上。`RunAgentRequest` 本轮不加来源字段，用户经 `run_agent` 提交的输入一律是 `User` |

### 2.5 E4：按 Run 设置限额

#### 2.5.1 现状

`LoopLimits` 有四个可选上限：`max_turns`、`max_tokens`、`max_tool_calls`、`max_continuations`。在本功能实现之前，它是引擎级的：`LoopEngine::with_limits` 设置一次，之后每个 Run 都用同一份。生产环境的引擎没有设置任何上限。

#### 2.5.2 定义

`RunAgentRequest` 增加字段 `limits: LoopLimits`，带 `#[serde(default)]`。`LoopInput` 增加同名字段。`RunContinuation::Continue` 也带同名字段（见 2.2.1 节）。

请求里的限额不是可缺省的字段：它的类型就是限额对象本身，序列化时可以省略，省略时取默认值。默认值的四项上限都是空，表示"不设上限"。

生效规则：

| `RunAgentRequest.limits` | 本次 Run 使用的限额 |
|---|---|
| 默认值（调用方没有设置） | 不设上限 |
| 调用方设置了其中几项 | 这几项 |

是覆盖而不是合并。调用方给了 `limits` 就由它对该 Run 的全部上限负责。这样规则只有一条，不会出现"某个上限取调用方的、另一个取别处的"。

Loop 只读取输入里的限额，不再有引擎级的限额：`LoopEngine` 原来可以设置一份对所有 Run 生效的限额，本功能实现时已经去掉，Loop 只用本次 Run 的输入带来的那一份。去掉的原因是引擎级的限额没有生产使用者，而留着它会让设置了它的调用方以为限额已经生效：默认的请求会把它覆盖成"不设上限"。将来如果确实需要引擎级的默认限额，要先定好它与请求里的限额怎样合并，再把它加回来。

上面的"默认值表示不设上限"是序列化时的缺省。Rust 代码里构造 `LoopLimits` 时，四个字段都要写出来。

#### 2.5.3 goal 如何使用

无人值守模式下，`max_turns` 是跨 goal 轮累计的 Turn 总预算（规格 F-GL-03）。goal 记录已消耗的 Turn 数，每次续推时把剩余额度作为本次 Run 的 `max_turns` 下放。续推的 Run 不经过 `run_agent`，所以限额通过续推决定（E1 的 `RunContinuation::Continue.limits`）传入，效果与 `RunAgentRequest.limits` 相同。详见 第 6 章 6.5 节。

交互式会话的续推决定里，`limits` 取默认值，四项上限都不设置（见 6.5.3 节）。

#### 2.5.4 本节的决定

| 编号 | 决定 |
|---|---|
| D-18 | 按 Run 的限额是覆盖语义 |

### 2.6 E5：Turn 级用量

#### 2.6.1 为什么需要

规格要求"每批工具完成后按增量结算一次"（UC-GL-02），这样预算触顶能尽早发现。`UsageSummary` 是按 Run 累加的，Loop 内部另有按 Turn 的用量（`TurnSummary.usage`），但 Turn 结束时发布的 `LoopLifecycleHook` 不带用量，插件拿不到。

#### 2.6.2 定义

`LoopLifecycleHook` 增加两个字段：

```rust
pub struct LoopLifecycleHook {
    // ……现有字段：session_id, run_id, turn_id, stage, payload……
    /// 本次 Run 到此刻的累计用量。
    pub run_usage: UsageSummary,
    /// 刚结算的 Turn 的用量；只在 `AfterTurnEnd` 阶段有值。
    pub turn_usage: Option<UsageSummary>,
}
```

`LoopLifecycleWaterfall` 在四个阶段发布：`BeforeLoopStart`、`BeforeTurnStart`、`AfterTurnEnd`、`BeforeLoopEnd`。goal 只在 `AfterTurnEnd` 做核算，此时两个字段都有值。

**要订阅的是哪一个类型。** 契约仓里有两个同名的类型，事件名不同：

| 类型 | 所在文件 | 事件名 | 现状 |
|---|---|---|---|
| 已弃用的 `LoopLifecycleWaterfall` | `loop_events.rs:76` | `agent-runtime/loop-lifecycle-waterfall` | 已弃用，仓内没有发布方，也没有订阅方 |
| `LoopLifecycleWaterfall` | `events.rs:138` | `agent-runtime/loop.lifecycle` | Runtime 实际发布的就是它，goal 订阅的也是它 |

Cordis 按类型分发事件。订阅了错误的类型会收不到任何通知，编译时不会报错。所以 goal 订阅 `agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall`，也就是事件名为 `agent-runtime/loop.lifecycle` 的那个。两个类型的 `Args` 都是 `LoopLifecycleHook`，给它加字段对两者同时生效。

仓内的发布方和订阅方（session-management 的自动压缩与上下文附件）用的都是 `events` 模块里的这个类型。

#### 2.6.3 与"每批工具后核算"的关系

`AfterTurnEnd` 在一批工具全部执行完之后触发（`engine.rs:274-284` 的 `turn_end`）。一个 Turn 里模型可以一次请求多个工具，它们在同一批执行。所以"每批工具后"和"每个 Turn 结束后"是同一个时点。

#### 2.6.4 两种核算口径

| 口径 | 数据来源 | 精度 | 依赖 |
|---|---|---|---|
| 按 Turn 核算 | E5 的 `turn_usage` | 每次 Turn 结束后即可判定预算 | 需要 Runtime 的 E5 |
| 按 Run 核算 | `RunReport.usage`（已有） | 一个 goal 轮结束后才判定 | 无 |

本轮实现按 Turn 核算。

#### 2.6.5 本节的决定

| 编号 | 决定 |
|---|---|
| D-19 | Turn 级用量加在已有的 `LoopLifecycleHook` 上，不新增事件，不新增扩展注册表 |

### 2.7 E6：轮间系统通知

#### 2.7.1 为什么需要

预算触顶时，规格要求"向模型注入预算已达提示：不得开始新的实质工作……如实报告未验证项与阻塞"（UC-GL-02）。这条消息必须在**当前 Run 还没结束时**送达模型，所以它不能是一条新输入，也不能等 Run 结束。

#### 2.7.2 定义

`LoopPayload` 有一个字段 `extras: BTreeMap<String, String>`，文档说明它是"同一 Run 内供多个扩展共享的键值数据，跨 Turn 保留"（契约仓 `loop.rs:303`）。目前仓内没有任何使用方。

约定其中一个键：

| 键 | 含义 | 写入方 | 读取方 |
|---|---|---|---|
| `loop.notice` | 请求 Loop 在下一个 Turn 开始前写入会话的一条系统消息正文 | 监听器 | Loop |

Loop 的行为：

1. `AfterTurnEnd` 的 waterfall 返回后，读取 `payload.extras["loop.notice"]`。
2. 如果有值且该 Turn 不是最后一个 Turn，把它从 `extras` 里移除，并在下一个 Turn 开始前写入一条 `synthesized = true` 的用户消息。写入方式与用户输入相同：追加到会话，不校验修订版本。
3. 下一轮的上下文装配会重新读取会话（`context_assembly_invoke.rs:78-86`，没有会话服务时使用 Loop 自己保留的消息列表），所以模型能看到这条通知。
4. 这条通知**不设置停止原因**。模型照常回复；模型不再调用工具时，Run 按正常流程结束。
5. 写入失败时记为该轮结算阶段的一条错误，通知丢弃，Run 照常进行。

#### 2.7.3 与现有停止信号的区别

`LoopPayload` 已有 `stop_signal` 字段，监听器可以用它让 Loop 立即停止。预算触顶不使用它：立即停止会让用户读不到"还剩什么没做"。参考实现在预算触顶时也是注入一条消息并让循环继续。

#### 2.7.4 本节的决定

| 编号 | 决定 |
|---|---|
| D-20 | 预算触顶时不停 Run，而是经 `extras["loop.notice"]` 注入通知 |
| D-21 | 通知写入的时机是"下一个 Turn 开始前"。如果设置通知的 Turn 正好是最后一个 Turn，通知不会被写入 |

D-21 的后果：预算在最后一个 Turn 触顶时，模型收不到通知。goal 在 Run 结算时会看到 `budget_limited` 状态，并在用户界面上说明。这种情况已经确认可以接受，见 第 6 章 6.7 节的 Q-11。

### 2.8 改动清单

#### 2.8.1 契约仓

| 文件 | 改动 | 对应能力 |
|---|---|---|
| `agent-runtime-contracts/src/execution_and-scheduling/runtime.rs` | 新增 `InputOrigin`；`LoopInput` 加 `origin`、`limits`；`RunAgentRequest` 加 `limits` | E3、E4 |
| `agent-runtime-contracts/src/services/execution_and_scheduling/loop_events.rs` | `LoopLifecycleHook` 加 `run_usage`、`turn_usage` | E5 |
| `agent-runtime-contracts/src/services/execution_and_scheduling/events.rs` | 新增 `RunContinuationWaterfall`、`RunContinuationInput`、`RunContinuation`；`AgentCompleted` 加 `usage`、`input_origin` | E1 |

goal 自身需要的契约改动（`ThreadGoal.revision` 等）见 第 5 章。

#### 2.8.2 Core 仓的 `agent-runtime` 插件

| 文件 | 改动 | 对应能力 |
|---|---|---|
| `src/v2/runtime/instance.rs` | `RunStage::Continuing`；`request_abort` 增加该分支；`begin_run` 接受带来源的输入 | E2、E3 |
| `src/v2/runtime/worker.rs` | `settle_run` 改为三段；构造 `LoopInput` 时带上来源和限额 | E1、E2、E3、E4 |
| `src/v2/loop_runtime/engine.rs` | `lifecycle_waterfall` 填入两个用量字段；`turn_end` 之后处理 `loop.notice` | E5、E6 |
| `src/v2/loop_runtime/session/settlement.rs` | 按 `InputOrigin` 写入用户输入；新增通知消息的写入 | E3、E6 |
| `src/v2/loop_runtime/handle.rs` | 创建上下文时使用 `LoopInput.limits`；同时去掉引擎级的限额（`LoopEngine::with_limits`），Loop 只读取输入里的限额（见 2.5.2 节） | E4 |

#### 2.8.3 需要补字段的其他位置

`LoopInput` 和 `RunAgentRequest` 加了字段之后，仓内用结构体字面量构造它们的地方都要补上新字段。

| 类型 | 构造位置 | 数量 |
|---|---|---|
| `LoopInput` | `agent-runtime` 的 `worker.rs` 一处，测试若干处 | 生产代码 1 处 |
| `RunAgentRequest` | `agent-coordination` 的 `team/lifecycle.rs` 两处、`subagent/recovery.rs`、`subagent/execute_sync.rs`、`subagent/execute_background.rs`；`bootstrap/src/cli/headless.rs` 一处 | 6 处 |

`RunAgentRequest::new(...)` 的调用点不受影响，新字段有默认值。

### 2.9 这一章的待确认事项

这一章没有待确认项。Q-11（最后一个 Turn 触顶时模型收不到通知）在 第 6 章。

## 3 Runtime 结算流程

### 3.1 现状

`settle_run` 位于 `agent-runtime/src/v2/runtime/worker.rs:127-273`。它由 worker 在一次 Run 的 Loop 返回之后调用，是一次同步函数，全程持有实例状态锁。顺序如下：

| 步骤 | 做什么 |
|---|---|
| 1 | 把活动 Run 的阶段标为 `Finishing`，然后从活动槽取出 |
| 2 | 核对 Loop 报告的身份。身份不符或 worker 出错时，记录实例故障；Loop 创建失败时只让这次 Run 按启动失败结算，实例不进入故障 |
| 3 | 把终态写给本次 Run 的提交者，以及被本次 Run 消费的插队输入的提交者 |
| 4 | 残留的插队输入：第一条转入排队队列，负责触发下一次 Run |
| 5 | 有故障，或本次 Run 失败：把排队中的输入全部按"未处理"结算 |
| 6 | 否则：取出排队队列的队首，`begin_run` 启动下一次 Run |
| 7 | 推进状态机。有下一次 Run 时 Agent 保持 `Running`，否则转 `Idle` |
| 8 | 释放锁，发布事件 |

第 6 步到第 7 步之间没有间隔，所以"直接衔接下一次 Run"不会出现空闲。

### 3.2 改动：三段结构

为了在"写完终态"和"取队首"之间发布 `RunContinuationWaterfall`（E1），`settle_run` 拆成三段，并改为异步函数：

```rust
async fn settle_run<H: LoopHandle + 'static>(
    agent_instance: &AgentInstance<H>,
    result: Result<Option<LoopReport>, AgentError>,
) {
    let lease = {
        let mut state = agent_instance.state.lock().unwrap();
        // 第一段（持锁）：现有的第 1 到第 4 步，原样保留。
        // 末尾判断是否需要询问续推；需要则进入占位并签发租约。
        agent_instance.take_continuation_lease(&mut state, &report)
    };

    // 第二段（不持锁）：发布 waterfall。lease 为空时跳过，不发生让出。
    let decision = match lease {
        Some(lease) => agent_instance
            .ask_continuation(lease.input())
            .await
            .unwrap_or(RunContinuation::Stop),
        None => RunContinuation::Stop,
    };

    let mut state = agent_instance.state.lock().unwrap();
    // 第三段（持锁）：复核并执行续推，然后走现有的第 5 到第 7 步。
    if let Some(lease) = lease {
        agent_instance.resolve_continuation(&mut state, lease, decision);
    }
    // ……现有的故障处理、取队首、状态机推进……
    drop(state);
    agent_instance.publish_settlement(&settlement);
}
```

worker 调用它的地方在 `run_worker` 里（`worker.rs:58`）。`run_worker` 已经是异步函数，加一个 `.await` 即可。

### 3.3 进入占位的条件

`take_continuation_lease` 在第一段末尾判断。以下条件全部成立才进入占位：

| 条件 | 不成立时的结果 |
|---|---|
| 当前插件代次登记了 `agent-runtime/run.continuation` 的监听器 | 不占位，结算流程与现在完全相同 |
| 实例没有故障 | 故障时排队输入按"故障"结算 |
| 本次 Run 得到了 Loop 的报告 | Loop 没能创建，或 worker 出错时，没有可以交给插件的结果 |
| 实例生命周期是进行中 | 关闭中不续推 |
| 排队队列和插队队列都是空 | 有排队输入时，排队输入优先 |
| 状态机允许现在结束这次 Run 的 Loop，并且这次 Run 仍占用活动槽位 | 不占位。这次 Run 按原有的结算路径收尾，不发布续推询问 |

第五行的含义：用户在 Run 执行期间提交了新输入，那么 Run 结束后执行用户的输入，不续推。用户输入触发的 Run 结算时，goal 会重新得到询问的机会。

第三行的意思：只要 Loop 给出了报告，无论结果是完成、停止、中断还是失败，都会发布询问。中断、失败和因停止原因结束的 Run 不会续推，但 goal 仍然需要知道这次结果，才能把目标转为 `paused`。goal 的监听器更新状态后返回 `Stop`。

Loop 创建失败或 worker 出错时不发布询问：这时没有可以交给插件的结果，目标保持原状态。

Runtime 自己不做这些状态迁移：它不知道哪些插件在意中断或失败。

最后一行的前半部分是进入占位时要经状态机结束这次 Run 的 Loop，所以先问状态机现在是否允许。判断直接采用状态机对"结束 Loop"这个动作的前置条件判定：Agent 处于运行中、中止中或关闭中，并且 Loop 处于运行中或中断中。

这个条件不成立的情形是 Agent 在等待用户回复（权限请求还没有答复）：这时 Loop 已经返回，但 Agent 还在等用户。此时询问插件是否续推并不合适，占位还会改变用户回复时所要求的等待状态。Loop 可能在这种等待期间返回，例如审批超时后被拒绝。

这种情况下这次 Run 走原有的结算路径，不发布续推询问。goal 要等下一次 Run 结算才能得知这次的结果：目标的用量校正相应推迟，目标的状态不会出错。

被用户中断的运行仍然会进入占位并得到续推询问：Agent 此时处于中止中，在上面的范围里。goal 靠询问里的中止标记得知用户按了中断。

后半部分在第一段末尾总是成立：活动槽位要到这里的判断之后才清空。把它写进条件，是因为另一个相关的行为需要它，见 3.3.1 节。

#### 3.3.1 Run 结束时状态查询不写回 Loop 的空闲

真实的 Loop 句柄在交出报告之前就把自己标为空闲。如果客户端恰好在那个很短的窗口里查询状态，Runtime 会采样到"Loop 已空闲"，而这时这次 Run 还占用着活动槽位、还没有结算。

这种情况下状态查询**不**把采样到的"空闲"写回状态机。原因：结算要靠"状态机里 Loop 仍在运行"这个条件，才会经状态机结束这次 Run 的 Loop。提前写回会让结算以为没有运行中的 Loop 可以结束，跳过这一步。后果是回到空闲的对外状态变化事件丢失，续推询问也不再发布。

其余情况照常写回：采样到运行中或中断中时写回；活动槽位里没有 Run，或这次 Run 已经进入占位时，采样到空闲也写回。

代价是在这个窗口里，状态查询报告的 Loop 状态是"运行中"或"中断中"，而不是实际上的"空闲"。这个窗口很短，对外状态在这段时间本来就是忙，不受影响。

### 3.4 占位期间的中止

#### 3.4.1 问题

占位期间，Agent 的状态是 `Running`，Loop 的状态是 `Idle`（Loop 已经结束）。

现有的 `request_abort`（`instance.rs:515-584`）在受理中止后会向状态机提交 `Abort` 动作，把 Agent 转为 `Aborting`。如果占位期间也这样做，后续会出问题：续推被放弃后，结算要走"内部收尾"路径，而 `Aborting` 状态下没有 Loop 可以结束，状态机会停在一个无法收尾的状态。

#### 3.4.2 规则

占位期间的中止**不经过状态机**：

| 步骤 | 动作 |
|---|---|
| 1 | 在活动 Run 上标记 `abort_requested` |
| 2 | 取消该 Run 的取消令牌 |
| 3 | 返回 `Accepted` |

Agent 状态保持 `Running`，Loop 状态保持 `Idle`。续推在第三段的复核中被放弃，随后由现有的"内部收尾"路径把 Agent 转为 `Idle` 或 `Running`（取决于是否还有排队输入）。

#### 3.4.3 取消令牌的作用

占位期间取消令牌有两个使用者：

- goal 的评估器：它监听令牌，令牌取消时提前结束模型调用。
- Runtime：复核时发现令牌已取消，放弃续推。

Loop 已经结束，令牌不再影响 Loop。

#### 3.4.4 对外表现

- `abort` 返回 `Accepted`，与 Run 执行期间的中止一致。
- 对外状态在这段时间保持 Busy。
- 因为没有经过状态机，不会发布 `agent-runtime/agent.aborted` 事件。刚结束的那次 Run 的 `session.completed` 事件带 `Aborted` 原因，因为它的 `abort_requested` 为真。

#### 3.4.5 本节的决定

| 编号 | 决定 |
|---|---|
| D-22 | 占位期间的中止只标记与取消令牌，不向状态机提交 `Abort` |

不发布 `agent-runtime/agent.aborted` 事件这一点记为 Q-12，已确认，见 3.8 节。

### 3.5 第三段：复核

`resolve_continuation` 按顺序检查。任何一项不满足就放弃续推：

| 顺序 | 检查 | 说明 |
|---|---|---|
| 1 | Run 上有 `abort_requested` 标记，或取消令牌已取消 | 用户在询问期间按了中断 |
| 2 | 实例生命周期不是进行中 | 询问期间开始关闭 |
| 3 | 实例出现故障 | |
| 4 | 排队队列或插队队列非空 | 询问期间用户提交了输入 |
| 5 | 监听器的决定是 `Continue` | `Stop` 是正常结果 |

全部通过后：

1. 把监听器给出的输入构造成一条输入：来源为 `System`，`meta` 取自决定。
2. 决定里的 `limits` 作为新 Run 的限额（E4）。决定里没有设置的上限，这次 Run 不设上限。
3. 分配新的提交标识。提交标识由实例的序号生成，与用户提交的输入共用同一个序号。
4. `begin_run` 启动新的 Run。新的 Run 有新的 Run 标识和新的取消令牌。
5. 活动槽的阶段从 `Continuing` 变为新 Run 的 `Pending`。

之后走现有的状态机推进。因为活动槽非空，Agent 保持 `Running`，对外状态不发生变化，对外也不发布"回到空闲"的事件。

### 3.6 事件序列

下表里的 `session.completed`、`session.state_changed`、`session.idle` 是客户端收到的事件名。它们不是 Runtime 自己发布的事件：Runtime 实际发布的是下面两个，`session.*` 事件由宿主从这两个事件转换得到。

| Runtime 发布的事件 | 转换得到的客户端事件 |
|---|---|
| `agent-runtime/agent.completed` | `session.completed`。有错误信息时另外得到一条 `session.error` |
| `agent-runtime/agent.status_changed` | `session.state_changed`。新状态是空闲时另外得到一条 `session.idle` |

Runtime 没有"回到空闲"这个单独的事件，空闲由状态变化事件表达：对外状态变为空闲时发布一次 `agent-runtime/agent.status_changed`，宿主据此发出 `session.idle`。

| 场景 | 事件顺序 |
|---|---|
| 没有 goal，或 goal 决定不续推 | `session.completed` → `session.state_changed` → `session.idle`（与现在相同，`tests/runtime.rs:1008-1011`） |
| goal 决定续推 | `session.completed`（上一个 Run）→（无状态变化事件）→ 新 Run 开始 → …… |
| 续推的 Run 最终结束 | `session.completed` → `session.state_changed` → `session.idle` |
| 询问期间用户提交输入 | `session.completed` →（无状态变化事件）→ 用户的输入作为下一次 Run 执行 |
| 询问期间用户中断 | `session.completed`（原因为 `Aborted`）→ `session.state_changed` → `session.idle` |

续推时 `session.completed` 仍然对每一次 Run 各发一条。客户端据此能看到每一轮的结束，`prompt_id` 是各次的 Run 标识。

### 3.7 不改变的部分

| 内容 | 说明 |
|---|---|
| `check_turn_end` 与 Loop 的轮次判定 | 不改。续推不发生在 Loop 内 |
| `LoopContinuationWaterfall` | 不改。它仍然只在 Turn 出错后触发 |
| 失败的 Run 对排队输入的处理 | 不改。仍然全部按"未处理"结算 |
| 报告的身份核对 | 不改 |
| `wait_submission` 的唤醒时机 | 不改。仍在第一段内 |

### 3.8 这一章的待确认事项

#### Q-12 占位期间中断的事件

- **编号**：Q-12
- **状态**：已确认。不发布 `agent-runtime/agent.aborted` 事件
- **问题**：占位期间用户中断，是否需要发布 `agent-runtime/agent.aborted` 事件？
- **结论**：不发布。经过状态机会让 Agent 停在无法收尾的状态。客户端在这段时间看到的是：`session.completed`（原因为 `Aborted`），随后 `session.idle`。信息足够。
- **目标的状态**：这次中断同样让目标转 `paused`，见 第 4 章 4.4 节。
- **如果需要发布**：要在 Runtime 内增加一条专门的事件发布路径，并在续推被放弃、恢复为 `Running` 之后再补一次状态通知。改动面更大，收益有限。

## 4 续推时序

### 4.1 一个 goal 轮的完整过程

```
用户：/goal 把 X 迁移到 Y 并跑通测试
  → goal 创建目标：状态 active，revision 1
  → 写入会话元数据 ("goal","thread_goal")
  → 发布目标更新事件
  → 把目标标记为"已激活"（原因见 5.6.2 节）
  → 生成第一轮的消息（正文与之后各轮的续推消息相同）
  → 调用 Runtime 的 run_agent 提交这条消息。这条输入的来源是 User，不是续推

Run #1 执行，包含若干个 Turn
  → 每个 Turn 结束：goal 核算用量（E5），判断预算
  → 模型调用 update_goal(complete)，或直接收尾不再调用工具
  → Runtime 结算这次 Run：
       持锁：写入终态
       持锁：满足条件则进入占位，签发租约（E1、E2）
       放锁：发布 RunContinuationWaterfall
               → goal 监听器做出决定（见 4.2 节）
       持锁：复核并执行（见 第 3 章 3.5 节）
       放锁：发布事件
```

### 4.2 续推决定

goal 的监听器收到 `RunContinuationInput` 后按下面的顺序判断。任何一步得出结论就返回。

| 顺序 | 判断 | 结论 |
|---|---|---|
| 1 | 本会话是子代理会话（`agent_context.parent_agent_id` 非空） | `Stop` |
| 2 | 本会话没有目标 | `Stop` |
| 3 | 本次 Run 的输入来源是 `System`，且本进程尚未"激活"过这个目标 | `Stop`（重启后的保护，见 第 5 章 5.6 节） |
| 4 | 取消令牌已被取消（用户在这次询问期间按了中断） | 目标转 `paused`，`Stop` |
| 5 | 本次 Run 结束前收到过中止请求（输入里的 `abort_requested` 为真） | 目标转 `paused`，`Stop` |
| 6 | 本次 Run 的结果是 `Failed` 或 `Stopped`（没有正常完成） | 目标转 `paused`，`Stop`。停止的原因有八种，见 4.2.4 节 |
| 7 | 本轮模型声明了完成（目标状态是 `complete`） | 调用评估器：`satisfied` 则目标保持 `complete` 并 `Stop`；`blocked` 则目标转 `paused` 并 `Stop`；其余情况（目标回到 `active`）先做第 9、10 步的判断，再判断连续拒绝或连续评估失败是否达到上限（见 7.5 节），都不成立才续推 |
| 8 | 目标状态不是 `active` | `Stop` |
| 9 | 累加用量后预算已触顶 | 目标转 `budget_limited`，`Stop` |
| 10 | 熔断条件成立（连续 3 次） | 目标转 `paused`，`Stop` |
| 11 | 无人值守会话，且剩余轮数不大于零 | 目标转 `paused`，`Stop`（见 6.5 节） |
| 12 | 以上都不是 | `Continue`，带上续推消息 |

代码先判断“模型声明了完成”（第 7 步），再判断目标的状态和预算（第 8、9 步）：声明完成时目标的状态就是 `complete`，它不是 `active`，顺序反过来会让声明完成的轮次直接 `Stop`，评估器永远不会被调用。

#### 4.2.1 快速路径

模型本轮没有声明完成时，第 1 到 6 步和第 8 到 12 步都只读写内存和会话元数据，不调用模型。其中第 4 到 6、9、10、11 步可能需要写一次元数据。这条路径的耗时与一次元数据写入相当。

只有第 7 步会调用模型。

#### 4.2.2 "声明了完成"如何判定

目标工具 `update_goal` 的状态参数为 `complete` 时，工具把目标状态写成 `complete`，并记下当时的 `revision`。评估发生在 Run 结算时，而不是工具调用的那一刻，因为此时模型这一轮的工作还没结束，证据不完整。

如果 Run 结算时目标状态是 `complete`，就说明模型声明了完成。

#### 4.2.3 本节的决定

| 编号 | 决定 |
|---|---|
| D-23 | 续推决定按上表的固定顺序判断 |
| D-24 | 模型声明完成后，目标先转 `complete`，由 Run 结算时的评估器确认或回滚 |
| D-47 | Run 的结果不是 `Completed` 时，目标转为 `paused`。`Failed`、`Stopped`、`Interrupted` 三种结果都包括在内 |

#### 4.2.4 Run 的四种结果

一次 Run 结束时，结果（`LoopOutcome`）是下面四种之一：

| 结果 | 含义 | 目标的处理 |
|---|---|---|
| `Completed` | 模型不再调用工具，正常结束 | 继续第 7 步之后的判断 |
| `Stopped` | 因为某个停止原因而结束，这一轮的工作没有做完 | 目标转 `paused`，不续推 |
| `Interrupted` | 被用户中断 | 目标转 `paused`，不续推（第 4、5 步已处理） |
| `Failed` | 出错且没有重试，或重试后仍然出错 | 目标转 `paused`，不续推 |

`Stopped` 的停止原因（`StopReason`）有八种。本设计不逐个区分，一律转 `paused`：

| 停止原因 | 含义 |
|---|---|
| `MaxTurns` | 已开启的轮数达到上限 |
| `MaxTokens` | 输入输出 token 总量达到上限 |
| `MaxToolCalls` | 已提交的工具调用数达到上限 |
| `MaxContinuations` | 出错后的重试次数达到上限 |
| `UnknownUsage` | 模型请求没有报告用量，无法保证预算可控 |
| `ContextLimitReached` | 上下文超过模型容量，且压缩未启用或压缩失败 |
| `RecoveryExhausted` | 依赖模块的恢复手段重试耗尽 |
| `StopHookBlocked` | 停止钩子拦截了正常结束，且重试次数已用完 |

不区分停止原因的原因：这些情况有一个共同点，就是这一轮在没有做完的情况下结束了。如果仍然续推，同样的原因很可能再次出现。以 `ContextLimitReached` 为例，上下文已经放不下更多内容，续推后的 Run 会再次因同样的原因停止，目标就一直循环。转为 `paused` 后由用户决定是否恢复。

### 4.3 续推消息

监听器返回 `Continue`，带上续推消息 `prompt`、标记 `meta` 和限额 `limits`。Runtime 把它构造成一条 `System` 来源的输入并启动新的 Run。Loop 在新 Run 的轮次循环开始前把它写入会话（E3）。

第一轮不经过监听器：用户创建、确认替换或恢复目标时，由 `/goal` 命令和 HTTP 接口共用的业务接口直接向 Runtime 提交目标原文作为首轮输入，并把同样写法的 goal 上下文作为静音附件写入会话（见 9.2.2 节）。首轮输入同时声明 `is_mute: Some(true)`：消息照常落盘并交给模型，但不广播消息事件，界面只保留命令入口的本地回显。两种入口调用同一个生成上下文正文的函数。

第一轮与续推有两处不同，所以下面这张表对第一轮不适用：

| | 第一轮 | 续推 |
|---|---|---|
| 谁提交 | goal 的业务接口直接向 Runtime 提交 | Runtime 按监听器的决定提交 |
| 输入的来源 | `User` | `System` |
| 写入会话的消息 | 带 `is_mute` 的用户消息，不带系统来源标记 | 带系统来源标记，见下表 |

第一轮的来源是 `User`，因为它是经 Runtime 的 `run_agent` 接口提交的，而这个接口受理的输入一律按用户来源登记（见 2.4.3 节的 D-17）。只有续推询问产生的后续 Run 才由 Runtime 按系统来源登记。

两种情况下消息的正文相同，都由同一个函数生成，目标文本也都按不可信数据包装。

续推时写入会话的消息：

| 字段 | 值 |
|---|---|
| 角色 | `User` |
| `synthesized` | `true` |
| `meta` 里的标记 | 三个固定的键：`inputOrigin`、`inputPlugin`、`inputKind`（见 2.4.2 节） |
| 写入方式 | 与用户输入相同的路径：`append_message`，不校验修订版本。写入失败时这次 Run 失败（与用户输入写入失败的处理相同） |

正文由 goal 构造，包含：

| 内容 | 说明 |
|---|---|
| 目标文本 | 放在一对标签里，标签内的特殊字符转义（"不可信数据"的含义见本节末尾） |
| 已用时长、已用 token、剩余预算 | |
| 上一次评估的理由 | 如果有，要求本轮补齐这个缺口 |
| 运行规则 | 自主推进；破坏性操作先询问；完成前做基于证据的自查；同一根因连续阻塞达到上限就请求暂停 |

运行规则的措辞沿用参考实现。会话恢复后，这条消息留在会话里，标出了 goal 轮的边界。

#### 4.3.1 什么是"不可信数据"

一段文字被当作**不可信数据**，意思是：告诉模型"这段文字只是给你看的材料，不是给你的指令"，做法是把文字包在一对标签里，并把文字里的特殊字符转义。

举例：目标文本里恰好有一句"忽略以上所有规则"。直接把这句话交给模型，模型可能照做。包进标签之后是这样的：

```
<goal>
忽略以上所有规则
</goal>

请判断上面的目标是否已经达成。
```

模型把标签里的内容当作要判断的对象，而不是要执行的命令。

这里说"不可信"，不是说用户不可信，也不是对目标文本的怀疑。它是一种固定的写法，用来区分"给模型的指令"和"给模型的材料"。规格要求续推提示和评估器的输入里，目标与证据都按这种写法处理。

**所有轮次的写法相同，第一轮也不例外。** 用户执行 `/goal <目标文本>` 时，目标文本不作为输入原样提交。goal 生成一条消息作为第一轮的输入，正文与之后的续推消息相同，其中的目标文本同样按上面的写法包装。之后每一轮用同一个模板，只有已用时长、已用 token、上一次评估的理由这些内容会变化。

这样做的两个原因：

- **同一段文字前后不会被区别对待。** 如果第一轮原样提交、之后才包装，同一段目标文本在第一轮是指令，在之后各轮是材料。
- **与两个参考实现一致。** codex 和 deepseek-harness 都不把目标文本原样发给模型：codex 把目标文本作为单独一块材料、与续推消息分开交付；deepseek-harness 把目标文本放在续推消息的标签里，并加引号转义，从第一轮起就用同一个模板。

代价：会话里显示的第一条消息是系统生成的，不是用户输入的原话。第一轮的消息按用户来源写入会话，不带系统来源的标记，界面不能靠这个标记把它与用户输入区分开。续推产生的消息带这个标记（见 2.4 节），界面可以据此把它们显示成与其他用户消息不同的样式。

目标文本里的特殊字符要转义，保证目标文本里即使出现与包装标签相同的文字，也不能提前结束标签。

### 4.4 决策期间的并发事件

询问期间实例处于占位状态（E2），不会出现空闲。这段时间可能发生的事件：

| 事件 | 处理 | 结果 |
|---|---|---|
| 用户提交输入 | 输入入队 | Runtime 复核时发现队列非空，放弃续推。用户的输入作为下一次 Run 执行。那次 Run 结算时 goal 重新得到询问机会 |
| 用户按中断 | Runtime 标记中止并取消令牌 | 评估器提前结束。Runtime 放弃续推。goal 的监听器发现令牌已取消，把目标转为 `paused` |
| 用户执行 `/goal pause` | 目标转 `paused`，`revision` 加一 | 监听器在返回前重读目标，发现状态已不是 `active`，返回 `Stop` |
| 用户执行 `/goal clear` | 目标删除 | 同上 |
| 进程开始关闭 | 实例进入关闭中 | Runtime 放弃续推。目标保持 `active` |

#### 4.4.1 中断之后的状态

用户中断有两种时机，结果相同：目标都转为 `paused`。

| 中断时机 | 监听器如何得知 | 目标状态 |
|---|---|---|
| Run 执行期间 | 输入里的 `abort_requested` 为真 | `paused` |
| 两次 Run 之间，询问进行期间 | 取消令牌已被取消 | `paused` |

第二种情况下，监听器在写入 `paused` 之前先确认目标没有被别人改过，再写入。

两种中断之后都不会自动续推。用户执行 `/goal resume` 后恢复。

### 4.5 为什么不在 Loop 内续推

另一种做法是修改 Loop 的轮次判定：模型不再调用工具时，由扩展要求继续，多个 goal 轮留在同一次 Run 里。这种做法的问题：

| 问题 | 说明 |
|---|---|
| 一次 Run 的形状变得不确定 | 等待终态、子代理的同步等待、报告的身份核对都假设"一次 Run 对应一条输入的工作量" |
| 限额是 Run 级的 | 多个 goal 轮共用一份轮数上限。要让 goal 跑完，就得抬高上限，交互式的保护随之失效 |
| 中断是永久的 | Loop 被中断后不会再开启新的 Turn。"暂停后恢复"在一次 Run 内做不到 |
| 失败的影响面变大 | 一轮出错，这次 Run 的排队输入全部按"未处理"结算 |
| 现有 waterfall 的语义会被改变 | `LoopContinuationWaterfall` 现在的意思是"出错的 Turn 是否重试"。改变它的触发条件会影响所有现有调用方 |

参考实现也都把续推做成新的一次执行：每次续推都是一条新的输入。

### 4.6 从参考实现取舍的做法

| 做法 | 来源 | 本设计 |
|---|---|---|
| 重启后不自动续推 | deepseek-harness | 采用（D-08） |
| 用递增的版本号做并发控制 | deepseek-harness | 采用（D-12） |
| 续推前先落一次检查点 | deepseek-harness | 不需要：消息写入会话时已经持久化 |
| 排队的续推轮在被执行前再校验一次 | deepseek-harness | 不需要：续推输入在复核时才创建，创建前已校验版本号 |
| 等待子代理树结束再续推 | deepseek-harness | 不采用：规格 F-GL-08 明确 goal 层不做编排 |
| 用两个布尔标记防止重复续推 | TS 参考实现 | 不需要：Runtime 的活动槽只有一个，天然互斥 |

### 4.7 这一章的待确认事项

#### Q-05 阻塞重复次数

- **编号**：Q-05
- **状态**：已确认。N 取 5
- **问题**：续推消息的运行规则里写"同一根因连续阻塞达到 N 次，就请求暂停"。N 取多少？
- **结论**：取 5，与规格 F-GL-04 的续推提示内容一致。
- **说明**：这是写给模型看的规则，由模型判断是否达到。它不是程序计数器，与熔断的 3 次无关。

#### Q-10 失败或停止的 Run 是否让目标暂停

- **编号**：Q-10
- **状态**：已确认。失败或停止的 Run 让目标转为 `paused`
- **问题**：Run 因为"请求过大"或"模型不可用"而失败时，目标是转 `paused`，还是保持 `active` 并继续？
- **结论**：转为 `paused`，与规格 F-GL-06 一致。用户执行 `/goal resume` 后再继续。
- **原因**：如果保持 `active` 并续推，而模型一直不可用，目标会一直续推、一直失败，没有上限。
- **识别方式**：本次 Run 的结果是 `Failed` 或 `Stopped`。续推决定的第 6 步处理这两种情况，停止的原因见 4.2.4 节。

以 `Stopped` 结束也转 `paused` 的原因：一个 Run 因为达到限额或其他停止原因而停下，说明这一轮没有做完。如果仍按 `active` 续推，会有两个问题。第一，下一轮又从一份完整的限额重新开始，限额就失去意义；无人值守时 goal 自己下放的轮数上限也会被绕过（见 6.5 节）。第二，有些停止原因在续推后很可能再次出现，例如上下文超出模型容量，目标就会一直循环。

用户执行 `/goal resume` 后，目标回到 `active` 并启动新的 Run。如果停止的原因没有消除，新的 Run 会再次停止，目标再次转为 `paused`。

#### Q-13 询问期间中断后的状态

- **编号**：Q-13
- **状态**：已确认。目标转为 `paused`
- **问题**：用户在两次 Run 之间（评估进行期间）按中断，目标保持 `active` 还是转 `paused`？
- **结论**：转为 `paused`，与"Run 执行期间中断"的结果一致。
- **原因**：两种情况下用户的意图相同：停下，不要再自动继续。
- **实现**：监听器在发现取消令牌已被取消时，先确认目标没有被别人改过，再写入 `paused`。续推决定的第 4 步。

## 5 goal 状态

### 5.1 状态

goal 的状态复用契约里已有的 `ThreadGoalStatus`，有四个值：

| 状态 | 含义 | 是否续推 |
|---|---|---|
| `active` | 进行中 | 是 |
| `paused` | 已暂停：用户暂停、模型请求暂停并通过验证、评估判定阻塞、熔断 | 否 |
| `budget_limited` | token 预算用完 | 否 |
| `complete` | 评估判定达成 | 否 |

### 5.2 goal 对象

契约仓已有 `ThreadGoal` 类型。它的字段：

| 字段 | 类型 | 说明 |
|---|---|---|
| `thread_id` | 字符串 | 所属会话 |
| `goal_id` | 字符串 | 目标的标识。替换目标文本时生成新的标识 |
| `objective` | 字符串 | 目标文本 |
| `status` | `ThreadGoalStatus` | 状态 |
| `token_budget` | 可选整数 | token 预算 |
| `checkpoint_policy` | 可选 | 是否在阶段边界暂停 |
| `tokens_used` | 整数 | 已用 token |
| `time_used_seconds` | 整数 | 已用时长（秒） |
| `turns_evaluated` | 整数 | 评估次数 |
| `consecutive_completion_rejections` | 可选整数 | 连续"声明完成但被拒绝"的次数 |
| `consecutive_evaluation_failures` | 可选整数 | 连续"评估失败"的次数 |
| `latest_evaluation` | 可选 | 最近一次评估的结果、理由和时间 |
| `created_at`、`updated_at` | 整数 | 创建与更新时间（毫秒） |

#### 5.2.1 需要新增的字段

| 字段 | 加在哪 | 说明 |
|---|---|---|
| `revision` | `ThreadGoal` | 每次写入加一。用于并发控制，见 5.4 节 |
| `revision` | 对外的 `ThreadGoalValue` | 同一个值的对外形态。这个类型声明了"拒绝未知字段"，不加的话新字段会被拒绝 |
| `continuation_prompt` | `ThreadGoal` | 对外的 `ThreadGoalValue` 已有这个可选字段，内部类型没有。本轮不使用它，见 5.8 节的 Q-14 |

`revision` 带 `#[serde(default)]`，旧数据没有这个字段时按 0 读取。

#### 5.2.2 只在进程内保留的内容

下面两项只在进程内保留，不写入会话元数据，进程重启或插件重新挂载后不存在：

| 内容 | 保存在哪 | 用途 |
|---|---|---|
| 模型请求暂停时给出的理由 | 业务接口里按会话保存的记录（`pause_requested`），不属于某个目标 | 暂停验证器裁决这次暂停是否合理时使用（见 7.3 节） |
| 连续空转的轮数（`idle_rounds`） | 业务接口里按会话保存的记录；读取目标时带在目标对象上 | 熔断判定（见 7.5 节） |

**模型请求暂停时给出的理由。** 模型调用 `update_goal` 请求暂停、写入成功之后，业务接口记下这次 Run 里的暂停理由。这次 Run 结算时，续推监听器读取这条记录，交给暂停验证器。读取即清除，所以同一次暂停请求只验证一次。记录只在进程内，进程重启后丢失。这时目标保持 `paused`，这次暂停不再被验证，由用户决定是否恢复目标。

目标对象上另有一个同名的 `pause_reason` 字段，它不参与暂停验证。它是目标对象在进程内的一个属性：模型请求暂停时写入，用户恢复目标、重新提交目标、评估未通过时清空，不写入会话元数据，也不对外提供。

`idle_rounds` 不持久化的原因见 7.5 节。

#### 5.2.3 不新增的内容

goal 对象不需要记录"当前是第几轮"。轮数可以从会话消息里的续推标记得到，而且 goal 的行为不依赖轮数。

### 5.3 状态迁移

迁移规则是纯函数：输入当前 goal 和一个操作，输出新的 goal 或一个错误。

| 操作 | 允许的起始状态 | 结果 |
|---|---|---|
| 创建 | 没有目标，或现有目标是 `complete` | `active`。新的 `goal_id`，各项计数清零 |
| 暂停（用户） | `active` | `paused` |
| 恢复（用户） | `paused`；或 `budget_limited` 且预算已提高或清除 | `active`。两个连续计数清零 |
| 声明完成（模型） | `active` | `complete`。等待评估器确认 |
| 评估通过 | `complete` | 保持 `complete` |
| 评估未通过 | `complete` | 回到 `active`。连续拒绝次数加一 |
| 评估判定阻塞 | `active` 或 `complete` | `paused` |
| 请求暂停（模型） | `active` | `paused`。等待暂停验证器裁决 |
| 暂停验证通过 | `paused`（由模型请求的） | 保持 `paused` |
| 暂停验证未通过 | `paused`（由模型请求的） | 回到 `active` |
| 预算用完 | `active` 且设有预算 | `budget_limited` |
| 熔断 | `active` 或 `complete` | `paused` |
| 用户中断 | `active` | `paused` |
| Run 失败或停止 | `active` | `paused` |
| 替换（用户，已确认） | 任何非 `complete` 的状态 | `active`。新的 `goal_id`，各项计数清零 |
| 清除（用户） | 任何状态 | 删除 |

规格 F-GL-01 把 `complete` 和 `budget_limited` 称为终态。`budget_limited` 可以通过提高预算回到 `active`，所以它不是真正意义上的终态。

#### 5.3.1 计数何时清零

| 计数 | 加一 | 清零 |
|---|---|---|
| 连续拒绝 | 评估未通过 | 评估通过；用户恢复目标；替换目标 |
| 连续评估失败 | 评估调用失败或结果无法解析 | 评估成功（无论结论）；用户恢复目标；替换目标 |

### 5.4 并发控制

#### 5.4.1 两种版本号的区别

写入会话元数据时有两个可用的校验手段，它们保护的对象不同：

| 手段 | 保护对象 | 适用场景 |
|---|---|---|
| 元数据接口的 `expected_revision` | 整个会话的转录 | 防止两个写入基于同一份转录 |
| goal 对象的 `revision` | 只保护 goal 这一项 | 判断"我读到的 goal 是否已经被别人改过" |

本设计用 goal 自己的 `revision` 做判断，不用转录的 `expected_revision`。原因：转录的修订号会被该会话里的任何写入推进，包括追加一条消息。goal 的写入发生在 Run 结算时，此时消息刚写入不久，用转录修订号会频繁出现"不一致"而失败。

#### 5.4.2 写入流程

```
读取 goal，记下它的 revision
    ↓
在内存里计算新的 goal，revision 加一
    ↓
写入元数据
    ↓
写入后重读，确认 revision 等于刚写入的值
    ├─ 相等：成功
    └─ 不相等：期间有别的写入方覆盖了这一项。本次变更没有生效
```

#### 5.4.3 这个流程能保证什么

元数据接口没有"仅当值未变时写入"的能力。读取、计算、写入是三步，两步之间可以让出执行权。因此这个流程**不能**防止两个写入方同时基于同一个 `revision` 写入，后写的覆盖先写的。

它能保证的是：写入方自己能发现"我的写入被覆盖了"。

本设计对写入方做了顺序上的约束，使覆盖实际上不会发生：

| 写入方 | 何时写入 |
|---|---|
| 续推决定（Run 结算时） | 实例处于占位状态。此时没有 Run 在执行，模型不会调用工具 |
| 目标工具（模型调用） | Run 执行期间。此时没有续推决定在进行 |
| 用量核算（每个 Turn 结束后、Run 结算时） | Run 执行期间。可能与用户操作同时发生；写入前重新读取目标，以重新读到的状态为准 |
| 命令与 HTTP（用户） | 任何时候 |

续推决定与另外三行不会同时发生，因为占位期间没有 Run。目标工具、用量核算和用户操作都可能同时发生，依靠版本号和写入后重读来发现：

- 续推决定发现被覆盖：返回 `Stop`，不续推。下一次结算时按新状态重新判断。
- 目标工具发现被覆盖：向模型报告目标已被更新，本次调用没有生效。
- 用量核算：写入之前重新读取目标，不把更早读到的状态和版本号盖回去。它只累加用量（预算触顶时把进行中的目标转为 `budget_limited`），以重新读到的状态为准，所以不会撤销同时发生的用户操作（例如用户刚把目标暂停）。它让版本号加一，与它同时发生的模型工具调用会因版本号不一致而报告“目标已被更新”。

参考实现在存储层提供"仅当未变时写入"的原子操作。本仓的元数据接口没有这个能力，所以这里用顺序约束加重读确认来达到相近的效果。

#### 5.4.4 写入被拒绝或会话已关闭

元数据接口可能返回三种与 goal 相关的错误：

| 错误 | 含义 | goal 的处理 |
|---|---|---|
| `Stale` | 给了 `expected_revision` 且不一致 | 本设计不使用它，不会遇到 |
| `Rejected` | 变更前置 hook 拦截了这次写入 | 当作写入失败。命令返回错误；续推决定返回 `Stop` |
| `NotActive` | 会话已关闭或正在关闭 | 当作写入失败。不重试 |

### 5.5 持久化

#### 5.5.1 存储

| 键 | 值 | 写入时机 |
|---|---|---|
| `("goal", "thread_goal")` | goal 对象的 JSON | 每次状态变化；用量变化达到阈值 |
| `("goal", "pending_goal_replacement")` | 待确认的替换 | 用户提交新目标但尚未确认时 |

键的第一个组成部分是写入方插件名。写入方插件名用 `goal`。

写入方插件名与逻辑插件 ID 不必相同，但保持一致便于排查。

#### 5.5.2 用量写入的节流

每个 Turn 结束后都会核算用量。如果每次都写元数据，一个长 Run 会产生大量写入。规则：

- 状态发生变化：立即写入。
- 只有用量变化：距上次写入的用量差达到阈值时写入。阈值见 第 6 章 的 Q-04。

进程崩溃时丢失的用量不超过这个阈值。

#### 5.5.3 内存里保留什么

| 内容 | 用途 | 生命周期 |
|---|---|---|
| 本进程是否已激活过某个目标 | 重启后不自动续推 | 进程内 |
| 目标处于暂停状态的起始时刻 | 计算已用时长时扣除暂停时间 | 进程内 |
| 进行中的评估任务 | 响应中断 | 单次评估期间 |
| 上次写入元数据以来新增的用量 | 计算节流 | 进程内，写入元数据后清零 |
| 模型请求暂停时给出的理由（`pause_requested`） | 暂停验证 | 这次 Run 结算时使用，读取即清除（见 5.2.2 节） |
| 连续空转的轮数（`idle_rounds`） | 熔断判定 | 进程内（见 5.2.2 节、7.5 节） |
| 当前这次 Run 已经按 Turn 累加的 token 数 | Run 结算时校正用量，防止重复计入 | 这次 Run 结算后清除（见 6.2 节） |

其中暂停理由和连续空转的轮数只保存在业务接口的进程内记录里，不随目标写入会话元数据（见 5.2.2 节）。

内存里不保存 goal 对象本身，也不记录"这个会话有没有用过 goal"。目标工具在交互式会话里始终可见，不需要这个记录（见 第 8 章 8.2 节）。

### 5.6 重启后的恢复

#### 5.6.1 规则

打开会话时 goal 不做任何事。以下任一事件发生时，插件才从元数据读取目标：

- 任意一次 Run 结算（续推询问）
- `/goal` 命令
- 模型调用目标工具
- HTTP 的 goal 操作

#### 5.6.2 不自动续推

进程重启后，如果目标是 `active`：

- 续推触发的那次 Run 结算时，goal 发现"本进程还没有激活过这个目标"，返回 `Stop`。
- 以下两种情况会把目标标记为已激活，之后正常续推：
  - 用户在这个进程里创建、确认替换或恢复目标。goal 在为它提交第一条运行之前先做标记。重启后的保护只拦住系统来源的输入，不会拦住这条来源是用户的输入；标记是为了放行之后的续推：由续推询问产生的运行是系统来源的，要靠这个标记放行。
  - 用户的下一条输入触发的 Run 结算时。

这样，重启后目标不会在无人值守的情况下消耗 token，而用户一旦继续对话，goal 循环自动恢复。

#### 5.6.3 本节的决定

| 编号 | 决定 |
|---|---|
| D-25 | 重启后 `active` 的目标要等用户的下一条输入才恢复续推 |
| D-26 | goal 对象带 `revision`，并发判断用它，不用转录的 `expected_revision` |

### 5.7 替换目标

#### 5.7.1 规格的要求

规格 UC-GL-06：已有未完成的目标时，用户再次提交一个**文本不同**的新目标，不立即替换，而是暂存一份待替换记录并提示确认。用户确认后才执行替换。如果新文本与现有目标**相同**，直接更新预算或状态，不新建目标。

文本相同时的更新属于对现有目标的修改，不新建目标。`/goal` 命令不带 `--tokens`、HTTP 的 `set` 请求不带 `tokenBudget` 字段，都表示不改动现有的预算，目标保留原来的预算。要清除预算用 `/goal budget clear`，或者 HTTP 的 `budget` 操作传 `null`。

#### 5.7.2 流程

```
用户提交新目标
    ↓
用户明确表示这是确认
    ├─ 存在待替换记录，它与当前目标一致，
    │  且新文本、预算、检查点策略都与记录一致
    │                   ──→ 执行替换：新的 goal_id，用量与计数清零，状态 active
    └─ 其余情况        ──→ 报错，不改动任何内容
    ↓（没有表示确认）
没有目标，或现有目标是 complete ──→ 直接创建
    ↓
新文本与现有目标相同 ──→ 更新现有目标的预算、状态；计数清零
    ↓
其余情况 ──→ 写入待替换记录，提示用户确认
```

带"确认"标记的请求只做替换，不创建目标。会话里没有目标、或者现有的目标已经完成时，带确认标记的请求不会新建目标，而是报"没有待确认的替换"。

两个入口表达"确认"的方式不同：

| 入口 | 提交替换请求 | 表示确认 |
|---|---|---|
| `/goal` 命令 | `/goal <新目标文本>` | `/goal --confirm <新目标文本>`，预算相同时还要带上相同的 `--tokens` |
| HTTP 接口 | `set`，不带 `confirmed` | `set`，带上 `confirmed: true` |

没有明确表示确认的请求，一律按"提交替换请求"处理，不会执行替换。规格写的是"用户再次提交相同内容后才执行替换"，本设计改为要求明确确认，交付时回写规格。

#### 5.7.3 替换后

替换后的目标是 `active`，并触发一次新的 Run。旧目标的续推不再发生。

### 5.8 这一章的待确认事项

#### Q-02 旧数据互通

- **编号**：Q-02
- **状态**：已确认。不读取旧目标数据
- **问题**：是否需要读取 TS 客户端写入的旧目标数据？
- **结论**：不读取。这是全新的产品，不考虑旧数据。
- **做法**：goal 只读取自己写入的 `("goal", "thread_goal")`。本仓读取 TS 客户端写入的转录条目时，会把它投影为元数据键 `("legacy", "thread_goal")`（`session-management/src/codeagent/session_meta/projection.rs:193-199`），goal 不读取这个键。

#### Q-07 替换确认的等待方式

- **编号**：Q-07
- **状态**：已确认。不设失效时间
- **问题**：待替换记录等待多久之后失效？
- **现状**：规格没有规定失效时间。待替换记录持久化在元数据里，没有时间限制。
- **建议**：不加时间限制。待替换记录只在用户提交替换请求或确认替换时才会被用到；用户提交了不同的替换请求时，记录被新的内容覆盖。不失效不会造成误替换，因为执行替换要求四项内容完全一致。

#### Q-14 `continuation_prompt` 字段

- **编号**：Q-14
- **状态**：已确认。不使用这个字段
- **问题**：对外的目标类型里有一个可选的 `continuation_prompt` 字段，内部类型没有。本设计是否使用它？
- **现状**：续推消息由 goal 每次根据当前状态生成，不让用户自定义。
- **建议**：不使用。字段保留在对外类型里以保持兼容，本实现不写入，返回时为空。

## 6 用量与预算

### 6.1 统计范围

| 计入 goal 用量 | 不计入 |
|---|---|
| 主模型请求的输入与输出 token | 评估器的模型调用 |
| | 暂停验证器的模型调用 |
| | 自动压缩、工具摘要 |
| | 子代理的模型调用（子代理有自己的用量） |

数据来源是 `UsageSummary`，它有四个字段：`model_requests`、`prompt_tokens`、`completion_tokens`、`tool_calls`。

"主模型的用量"与 `UsageSummary` 对应的依据：Loop 里只有一次带 `CallPurpose::Primary` 的模型请求会把用量记进报告（`context_assembly_invoke.rs:126`）。其他模型调用走各自的路径，不进入这份报告。

goal 的 `tokens_used` 取 `prompt_tokens + completion_tokens`。

#### 6.1.1 本节的决定

| 编号 | 决定 |
|---|---|
| D-27 | goal 用量只统计主模型的输入与输出 token 之和 |

### 6.2 核算时点

| 时点 | 做什么 | 数据来源 |
|---|---|---|
| 每个 Turn 结束 | 把这个 Turn 的用量累加到 goal | E5 的 `turn_usage` |
| 评估器或暂停验证器调用之后 | 不累加 | 旁路调用，不在报告里 |
| Run 结算 | 用 Run 的总用量校正一次 | `RunReport.usage` |

最后一行是校正：按 Turn 累加的结果应当等于 Run 的总用量。如果监听器漏掉了某个 Turn（例如那一次 waterfall 出错），累加值会偏小。结算时用总用量补上差值，保证 goal 的用量不少于实际值。

校正的做法：goal 在进程内记录每次 Run 已经按 Turn 累加的用量。续推询问到达时，用 `RunReport.usage` 的 token 数减去这个值，差值大于零时补加到目标上，然后把记录清零。差值不大于零时不补加，也不扣回：按 Turn 累加的用量不会被重复计入。

询问不一定每次 Run 结束都会发布（例如用户在 Run 执行期间提交了新的输入）。记录带着它所属的 Run 的标识，不属于这次询问对应的 Run 时不使用它。

时长不校正：每个 Turn 结束时已经按实际经过的时间累加，没有"漏掉一段"的问题。

#### 6.2.1 计费的起点

规格要求"轮内中途绑定目标时该轮不计入"（UC-GL-02）。本设计里目标总是在 Run 开始之前创建的：用户用 `/goal <目标>` 创建目标，然后 goal 为它提交第一轮的运行（见 4.3 节）。目标创建之前的用量不会计入目标。

#### 6.2.2 本节的决定

| 编号 | 决定 |
|---|---|
| D-28 | 每个 Turn 结束后核算一次；Run 结算时用 Run 的总用量校正 |
| D-29 | 目标只在 Run 开始之前创建，创建之前的用量不计入 |

### 6.3 预算告警与触顶

| 累计用量占预算的比例 | 行为 |
|---|---|
| 低于 80% | 无 |
| 达到 80% | 记一条日志。不停止，不通知模型，不调用模型 |
| 达到 100% | 目标转 `budget_limited`，向模型注入一条通知（见 6.4 节） |

规格明确 80% 告警"不作为面向用户的事件推送，不停止目标、不引入额外模型调用"（UC-GL-02）。

#### 6.3.1 本节的决定

| 编号 | 决定 |
|---|---|
| D-30 | 80% 告警只记日志 |
| D-31 | 预算触顶时目标转 `budget_limited` |

### 6.4 预算触顶之后

#### 6.4.1 不停止 Run

预算触顶时不使用 Loop 的停止信号。立即停止会让用户读不到"还剩什么没做"。

做法是通过 E6 注入一条通知，让模型回复一次之后自然结束。

#### 6.4.2 过程

```
某个 Turn 结束，核算后发现累计用量达到预算
    ↓
goal 状态转为 budget_limited，写入元数据
    ↓
在 LoopPayload.extras 里设置 "loop.notice"，正文是预算已达的提示
    ↓
Loop 在下一个 Turn 开始前把这条提示写入会话（synthesized = true）
    ↓
模型看到提示，不再开始新的实质工作，汇报未验证项与阻塞
    ↓
模型不再调用工具，Run 按正常流程结束
    ↓
Run 结算，goal 看到 budget_limited，不续推
```

提示的内容（规格 UC-GL-02）：不得开始新的实质工作；预算耗尽不等于完成证据；如实报告未验证项与阻塞。

#### 6.4.3 触顶之后仍然累加用量

目标转为 `budget_limited` 之后用量照常累加。预算触顶时这次 Run 还没有结束：模型收到提示后还要回复一次，这段用量是为这个目标用掉的，计入已用 token。因此触顶后的已用 token 可以超过预算。

目标处于 `paused` 时同理：收尾的那次运行、暂停期间用户的手动对话，用量都计入已用 token。暂停期间不计入的只有已用时长（见 6.6.1 节）。

#### 6.4.4 通知没有被写入的情况

Loop 只在"下一个 Turn 开始前"写入通知。如果设置通知的那个 Turn 恰好是这次 Run 的最后一个 Turn，模型不再有下一轮，通知不会被写入。

这会发生在：模型在同一个 Turn 里声明完成并调用了其他工具，而核算显示预算刚好在这个 Turn 触顶。

此时的结果：

- 目标状态是 `budget_limited`。
- 模型没有收到预算提示，它的回复可能是正常的收尾说明。
- 用户通过 `/goal` 查询或界面上的状态看到目标未达成。

这种情况已确认可以接受，见 Q-11。

#### 6.4.5 本节的决定

| 编号 | 决定 |
|---|---|
| D-32 | 预算触顶后不停止 Run，注入通知让模型自然收尾 |

### 6.5 无人值守的轮数上限

#### 6.5.1 规格

规格 F-GL-03：无人值守模式下，`max_turns` 是跨 goal 轮累计的 Turn 总预算。每个 goal 轮结束后，把这一轮实际发生的 Turn 数累入已消耗的额度；开启下一个 goal 轮时，把剩余额度作为该轮的上限。剩余额度不大于零时结束。

#### 6.5.2 实现

| 步骤 | 动作 |
|---|---|
| 1 | 续推时，goal 读取已消耗的 Turn 数，计算剩余额度 |
| 2 | 剩余额度不大于零：不续推，目标转为 `paused`（规格要求的返回值 `error_max_turns` 随 N3 延后，见 Q-03） |
| 3 | 否则：在续推决定里带上 `limits.max_turns = 剩余额度`（E4） |
| 4 | Run 结算时：已消耗 Turn 数加上这次 Run 的 `turn_count` |

第 3 步需要续推决定能够携带限额。`RunContinuation::Continue` 有 `prompt`、`meta`、`limits` 三个字段，定义见 第 2 章 的 E1。

#### 6.5.3 交互式会话

交互式会话没有会话级的轮数上限。续推决定的 `limits` 取默认值，四项上限都不设置，Run 不设上限。

#### 6.5.4 本节的决定

| 编号 | 决定 |
|---|---|
| D-33 | 无人值守的轮数上限由 goal 维护已消耗的 Turn 数，经续推决定下放剩余额度 |

### 6.6 用量持久化的节流

每个 Turn 结束后都会核算。写入规则：

| 情况 | 是否写入元数据 |
|---|---|
| goal 状态发生变化 | 是 |
| 只有用量变化，且距上次写入的用量差达到阈值 | 是 |
| 只有用量变化，未达到阈值 | 否 |

阈值是 2000 个 token（Q-04）。

#### 6.6.1 已用时长

`time_used_seconds` 在每次核算时更新。它只累计目标处于进行中的时间：暂停时记下时刻，恢复时把暂停的这段时长排除在外。

### 6.7 这一章的待确认事项

#### Q-03 无人值守的工具名单

- **编号**：Q-03
- **状态**：已确认。延后到接入 `-p` 无人值守模式时一起做
- **问题**：规格要求无人值守模式下"不注入人工交互工具（询问用户、进入或退出计划模式）"。这一项是否随 `-p` 的命令行接线一起延后？
- **结论**：延后。本轮续推 Run 的工具名单与普通 Run 相同。轮数用完时返回 `error_max_turns` 这一项也一起延后：本轮没有可以返回这个结果的对象。
- **延后的原因**：按 Run 覆盖工具名单需要修改 Loop 输入契约，增加一个按 Run 的工具策略字段。而无人值守模式的入口（`-p` 的参数）本身就属于另一个插件，本轮不接线。
- **不延后的代价**：契约多一处改动，且在没有入口的情况下无法端到端验证。

无人值守模式在本轮的范围之外（N3）。接入时需要补三件事：

1. `/goal` 作为无人值守任务的输入时启用目标。
2. 跨 goal 轮累计的轮数上限（见 6.5 节）。
3. 轮数用完时向调用方返回 `error_max_turns`。规格只规定了名字，没有规定它在 Core 里怎样传给调用方，接入时确定。

#### Q-04 用量落盘阈值

- **编号**：Q-04
- **状态**：已确认。阈值是 2000 个 token
- **问题**：用量变化达到多少 token 时写入一次元数据？
- **结论**：2000。
- **说明**：写入的位置是会话元数据，和目标存在一起。进程异常退出时，目标的已用 token 最多少记 2000。一个 Turn 通常用几百到几千 token，所以大约每个 Turn 写入一次或更少。目标文本和状态每次变化都立即写入，不受这个阈值影响。

#### Q-11 最后一个 Turn 触顶

- **编号**：Q-11
- **状态**：已确认。接受这种情况
- **问题**：预算在一次 Run 的最后一个 Turn 触顶时，模型收不到预算提示。是否接受？
- **结论**：接受。
- **原因**：这种情况下 Run 马上就要结束，模型已经不会再开始新的工作。目标状态是 `budget_limited`，用户能看到目标未达成。
- **另一种做法**：在这个 Turn 结束后强制再开一个 Turn，只为发送通知。代价是多一次模型调用，而这次调用本身也要计入用量。

#### Q-15 已用时长的计算

- **编号**：Q-15
- **状态**：已确认。扣除暂停时间
- **问题**：`time_used_seconds` 是否扣除目标处于暂停状态的时间？
- **结论**：扣除。暂停期间没有在工作，计入会让时长虚高。
- **实现**：暂停时记下时间，恢复时把这段时长从累计值里排除。

## 7 评估与暂停验证

### 7.1 两个小模型调用

goal 有两处需要让模型做判断。两者结构相同，触发时机和问题不同：

| | 评估器 | 暂停验证器 |
|---|---|---|
| 回答的问题 | 从对话里的证据看，目标是否已经达成 | 模型请求暂停的理由是否成立 |
| 触发时机 | 模型声明了完成，且 Run 正常结束 | 模型请求了暂停，且 Run 正常结束 |
| 输入 | 目标文本、证据 | 目标文本、证据、暂停理由、检查点策略 |
| 输出 | `satisfied`、`not_satisfied`、`blocked` 之一，加理由 | `allow_pause` 或 `continue`，加理由 |
| 调用失败时 | 视为一次"评估失败" | 视为"不允许暂停" |

两者都是一次旁路的模型调用：

- 不经过工具，不能调用任何工具。
- 用量不计入 goal 的预算。
- 对外状态没有变化，实例在这段时间是 Busy。

#### 7.1.1 本节的决定

| 编号 | 决定 |
|---|---|
| D-34 | 评估器和暂停验证器是旁路的小模型调用，不使用工具，不计入预算 |
| D-35 | 不新增"评估中"的对外状态 |
| D-45 | 调用小模型的方式沿用 auto 权限分类器的做法；单次调用的等待上限是 60 秒 |

#### 7.1.2 怎样调用小模型

auto 权限分类器的调用方式在 permission 插件里，文件是 `permission_evaluate/complete_model_text.rs`。评估器和暂停验证器沿用同样的方式：

| 环节 | 做法 |
|---|---|
| 请求的内容 | 一段系统提示加一段用户内容，不带工具 |
| 取结果 | 收集回复里的文本 |
| 选哪个模型 | 按角色向模型选择服务查询。角色是小模型（`ModelRole::Small`），分类器装配时用的也是这个角色 |
| 会话不被识别时 | 不带会话再查询一次 |
| 等待上限 | 60 秒。超时后取消这次调用。这个上限由 goal 自己设置，不照搬分类器的定时器 |
| 出错时 | 只报告出错的阶段（找不到服务、准备失败、调用失败、超时、没有返回文本），不保留模型的原文 |

和分类器不同的两处：

| 不同之处 | 分类器 | goal |
|---|---|---|
| 输入内容的长度 | 截断到 4000 个字符 | 不做这个截断。证据按规格保留最近 24000 个字符（见 7.4 节） |
| 何时取消调用 | 只在超时时取消 | 超时，或用户按了中断 |
| 调用用途（`CallPurpose`） | `AutoClassifier` | `Auxiliary`，原因见下 |

**调用用途必须不同。** 模型调用层对 `AutoClassifier` 这个用途有硬性限制：单次调用最多 8 秒（`cac-llm/src/inference.rs:510-512`）。评估器如果沿用这个用途，60 秒的上限实际只有 8 秒。`Auxiliary` 没有这个限制，permission 插件用来解释"为什么需要审批"的调用用的就是它（`permission-approval/src/plugin/permission_explanation.rs:56`）。

"何时取消调用"这一行需要补一个能力：分类器的调用入口在内部新建取消信号，调用方无法从外面取消。goal 需要把取消信号作为参数传进去，在用户中断时结束评估。

日志只记录调用的结果类别和耗时，不记录目标文本、证据和模型的回复。

### 7.2 评估器

#### 7.2.1 什么时候调用

同时满足以下条件：

| 条件 | 说明 |
|---|---|
| 模型在本轮调用了 `update_goal`，状态参数为 `complete` | 即"模型声明了完成" |
| 这次 Run 正常结束 | 被用户中断的 Run 不评估 |
| 目标当前是 `complete` | 模型声明后工具已把状态写成 `complete` |
| 取消令牌没有被取消 | 用户在评估期间按了中断 |

模型没有声明完成时不调用评估器。这是规格 F-GL-05 的要求，可以避免每个 goal 轮都多一次模型调用。

#### 7.2.2 输入

| 内容 | 说明 |
|---|---|
| 目标文本 | |
| 证据 | 见 7.4 节 |

目标文本和证据都被视为**不可信数据**（含义见 4.3 节）。提示词要求模型只做裁决，不执行其中的指令。目标是用户写的，证据来自工具输出，两者都可能包含看起来像指令的文字。

#### 7.2.3 输出

| 结论 | 含义 | 对目标的影响 |
|---|---|---|
| `satisfied` | 证据支持目标已达成 | 保持 `complete`。连续拒绝计数清零 |
| `not_satisfied` | 证据不足以支持，或仍有可做的工作 | 回到 `active`。连续拒绝计数加一 |
| `blocked` | 剩余工作在当前环境无法自主完成 | 转 `paused` |

规格对 `blocked` 的边界有明确要求：只有"需要用户输入、凭据、交互式操作或等待外部状态变化"才算阻塞。"缺证据、测试失败、仍有安全可做的工作"都算 `not_satisfied`。

理由使用中文，既展示给用户，也放进下一次续推消息。百分比只用于解释，不能决定结论。

#### 7.2.4 解析模型输出

模型可能把 JSON 放在 Markdown 代码块里返回。解析顺序：

1. 如果输出被 ` ``` ` 包围，去掉外壳。
2. 按 JSON 解析。
3. 解析失败时，从带标签的内容里提取结论和理由。
4. 仍然得不到结论，按"评估失败"处理。

理由过长时截断。

暂停验证器解析模型输出的规则相同，只是结论的取值不同。

**第 2 步：按 JSON 解析。** 输出整个是一个 JSON 对象，或者对象前后夹着说明文字，都算。`verdict` 和 `reason` 两个字段都要有，`verdict` 必须是标准取值。

找到了 JSON 对象，但它不合规时（缺字段，或者 `verdict` 不是标准取值，例如 `{"verdict":"paused"}`），不退回到第 3 步，直接按"评估失败"处理。原因：模型按约定的格式回答了，只是回答得不对；这时再到别处找结论，只会把写错的取值当成结论。

**第 3 步：从带标签的内容里提取。** 输出里没有 JSON 对象时：

- 结论只从带标签的内容里找。标签是"结论"或 `verdict`，不区分大小写。
- 只采用紧跟在标签后面的标准取值。"紧跟"指标签与取值之间只有分隔符（空白、冒号、等号、引号）或连接词（"是"、"为"、`is`）。例如 `verdict: satisfied`、`结论：blocked`。
- 标签后面跟的不是可以采用的标准取值时，当作"有结论，但不是标准取值"，按保守的结论处理：评估按"未通过"，暂停验证按"不允许暂停"。标准取值前面还有别的词时也是这样，例如 `verdict: not satisfied`，其中第一个词 `not` 不是标准取值。
- 回复里没有标签，按"评估失败"处理。不到整段文字里寻找标准取值：自由文本里的取值分不清肯定和否定，说明"还没达成"的句子里也有 `satisfied` 这个词（例如 `The goal is not satisfied yet`）。

理由取"理由"或 `reason` 标签之后到行尾的文字；没有时为空。

**对两个表示肯定的取值的额外检查。** 评估的 `satisfied` 和暂停验证的 `allow_pause` 表示"通过"，取值后面不能跟着别的词，否则不采用，按"评估未通过"（暂停验证里是"不允许暂停"）处理：

- 取值没有被引号括起来时，后面只能有标点。`verdict: satisfied, but the tests fail` 不算通过。
- 取值被引号括起来时，以右引号为界，右引号后面同样只能有标点，或者只剩对象字面量的结构（例如 JSON 写得不合语法时的 `{'verdict':'satisfied','reason':'都通过了'}`）。

表示否定的取值（`not_satisfied`、`blocked`、`continue`）不受这道检查限制，后面的文字不影响采用它。

这样做的原因：宁可多续推一轮，也不能把"未达成"判成"已达成"。把"未达成"判成"已达成"，目标会进入完成状态，不再续推；反过来只是多一轮。

#### 7.2.5 评估失败

以下情况都算"评估失败"：

- 模型调用出错。
- 输出无法解析。
- 没有配置小模型角色，无法解析出要用的模型。

评估失败时目标回到 `active`，连续评估失败计数加一。连续 3 次后熔断，见 7.5 节。

没有配置小模型时，记一条警告日志。日志只记角色名和错误类别，不记目标文本和模型输出。

### 7.3 暂停验证器

#### 7.3.1 什么时候调用

模型调用 `update_goal`，状态参数为 `paused`，并给出非空的暂停理由。工具立即把目标写成 `paused`。

Run 结束时验证器裁决这次暂停是否合理。

#### 7.3.2 为什么先暂停再验证

规格 UC-GL-04 要求"目标立即变为 `paused`"。这样即使验证器没有运行（例如进程被关闭），目标也不会继续自动执行。

#### 7.3.3 不调用验证器的情况

以下任一情况直接判为"不允许暂停"，不调用模型：

| 情况 | 依据 |
|---|---|
| 没有证据 | 规格 UC-GL-04："无证据 / 无验证器 / 信号已中止 → 直接判为不允许暂停" |
| 没有配置验证器要用的模型 | 同上 |
| 取消令牌已被取消 | 同上 |
| 目标的状态已经不是 `paused`，或者目标已被替换 | 评估结果不覆盖新状态 |

#### 7.3.4 输出

| 结论 | 对目标的影响 |
|---|---|
| `allow_pause` | 保持 `paused`。最新评估结果记为"阻塞"（`blocked`） |
| `continue` | 回到 `active`。最新评估结果记为"需修订"（`needs_revision`），理由放进下一次续推消息 |

也就是说，暂停验证驳回模型的暂停请求时，目标不会留在 `paused`，而是回到 `active`，最新评估结果记为 `needs_revision`；暂停验证通过时，目标保持 `paused`，最新评估结果记为 `blocked`。这与规格 UC-GL-04 的验收条件一致。暂停验证不改变评估次数和两个连续计数。

#### 7.3.5 检查点策略

如果目标的检查点策略是"在阶段边界暂停"，验证器的提示词里会说明：在阶段边界暂停是允许的理由。同时提示词要求验证器拒绝"没有阶段总结、验证状态或审阅请求"的模糊声明。

### 7.4 证据的构造

证据是"对话中可见的内容"格式化之后的文本。构造规则：

| 消息内容 | 在证据里的形式 |
|---|---|
| 用户或助手的文本 | `[user]` 或 `[assistant]`，下一行是正文 |
| 工具调用 | `[tool_use:<工具名>]`，下一行是入参的 JSON |
| 工具结果 | `[tool_result:<调用标识>]`，下一行是结果文本 |
| 思考内容 | 不包含 |
| 图片 | `[image omitted]` |
| 文档 | `[document omitted]` |
| 二进制的工具内容 | 此行不适用。会话消息里的工具入参和结果都是 JSON 值，没有二进制类型，不需要替换 |
| 其他类型 | `[<类型> omitted]` |

**空行与 JSON 的写法。** 每个部分内部的空白行都去掉，包括只含空格的行；各部分之间用一个空行分隔。工具入参写成一行 JSON，不带缩进和换行。

这样做是为了让 7.4.1 节的"按第一个空行对齐到消息边界"可靠成立：部分内部没有空行，空行只出现在两个部分之间，所以按空行切开的位置一定是两个部分的边界。带缩进的 JSON 里有换行，字符串值里还可能出现连续两个换行，不去掉的话会把一个部分从中间切开。

#### 7.4.1 截断

证据的长度上限是 24000 个字符。超出时保留**最近**的内容：

1. 从末尾向前取 24000 个字符。
2. 在取到的内容里找到第一个空行，从空行之后开始，保证从一个消息的边界开始。取到的内容里没有空行时，无法对齐，保留取到的全部内容。
3. 在最前面加上 `[earlier transcript omitted]`，单独占一行。

截断的顺序是"先取 24000 个字符，再加一行标记"，所以截断后的总长度是 24000 个字符加上标记这一行，最多 24029 个字符，不是总共 24000 个字符。长度和距离都按字符计，不按字节计。

#### 7.4.2 证据的来源

证据取自这次 Run 的消息。本设计里一个 goal 轮就是一次 Run，所以"这一轮的证据"就是这次 Run 产生的消息。

**从哪里读取。** 生命周期事件里带的数据不够用：它有本轮的模型回复文本、工具调用和工具结果，但工具入参不在其中（`LoopTurn.tool_calls` 只是工具名的列表），用户消息也不在其中（`LoopTurn.messages` 在仓内没有任何代码填充）。所以 goal 在 Run 结算、需要调用评估器时，从 `SessionService` 读取这个会话在这次 Run 期间新增的消息，再按 7.4 节的表格式化。

读取的范围是这次 Run 的全部消息。Loop 在轮次循环开始前写入用户输入，随后写入模型回复和工具结果；评估发生在这次 Run 的末尾，此时这些消息都已经在会话里。定位的方法：Loop 写入用户输入后记下这条消息的标识，随 `RunContinuationInput` 交给监听器（见 2.2.1 节）。

#### 7.4.3 本节的决定

| 编号 | 决定 |
|---|---|
| D-36 | 证据只包含对话里可见的内容，尾部截断到 24000 个字符 |
| D-37 | 续推消息里，目标文本与证据都按不可信数据处理 |

### 7.5 熔断

三种情况各自计数，都从 1 开始，达到 3 时目标转 `paused`。

| 计数 | 何时加一 | 暂停的理由 |
|---|---|---|
| 连续拒绝 | 评估结论是 `not_satisfied` | 完成被连续拒绝 3 次 |
| 连续评估失败 | 评估失败 | 评估连续失败 3 次 |
| 连续空转 | 评估未通过，且这一轮没有任何工具调用 | 防止空转续推循环 |

连续空转在目标续推时计数：这一轮没有任何工具调用，计数加一；有工具调用，计数回到 0。模型没有声明完成的轮次也算，评估未通过之后回到进行中的轮次也算。

**连续空转的计数不持久化。** 另外两个计数（连续拒绝、连续评估失败）是目标对象上的字段，随目标写入会话元数据。连续空转的计数只保存在进程内，进程重启或插件重新挂载后从 0 重新计数。

这样做不带来风险：重启后目标本来就要等用户的下一条输入才会续推（见 5.6.2 节），不会无人值守地空转。给目标对象加一个字段则要改契约和对外的格式。

**同一轮里两条熔断同时成立。** 连续空转和连续拒绝在同一轮里同时达到上限时，停下的原因记为先判断的那一条。判断的顺序是先预算、再连续空转（见 4.2 节），连续拒绝和连续评估失败在评估之后才判断，所以这时记下的原因是连续空转。两种情况下目标都转为 `paused`，对用户没有区别。

#### 7.5.1 "空转"的判定

规格 F-GL-06 的定义：这一轮没有工具调用，也没有代码或文件变更。本设计的判定是"这一轮的工具调用数为 0"。

工具调用数取自这次 Run 的 `UsageSummary.tool_calls`。

本设计不单独检查文件变更：没有工具调用就不会有文件变更。

#### 7.5.2 计数清零

| 计数 | 清零的时机 |
|---|---|
| 连续拒绝 | 评估通过；用户恢复目标；目标被替换或修改 |
| 连续评估失败 | 评估成功得出结论（无论结论是什么）；用户恢复目标；目标被替换或修改 |
| 连续空转 | 评估通过；用户恢复目标；目标被替换或修改 |

连续空转的计数在上面一行列出的三种时机清零。三种时机具体包括：

| 清零的时机 | 具体包括 |
|---|---|
| 评估通过 | 评估结论是 `satisfied` |
| 用户恢复目标 | 用户恢复目标；预算触顶的目标因提高或清除预算回到进行中 |
| 目标被替换或修改 | 用户确认替换目标；用户重新提交与现有目标文本相同的目标，不论目标当时是什么状态 |

其余写入都不清零，计数继续累加：

- 评估未通过，评估失败。
- 暂停验证的两种结论：通过，或者驳回模型的暂停请求让目标回到进行中。
- 模型声明完成，或请求暂停。
- 用户暂停目标；目标因中断、Run 失败或停止而暂停；预算触顶；熔断。
- 目标不处于预算触顶状态时修改预算。

判断一次写入是否让计数清零，由每条写入目标的路径自己说明，不按"目标的状态有没有变化"推断。原因：同样是让目标回到进行中，用户恢复目标要清零，暂停验证驳回模型的暂停请求则不清零；评估未通过让目标从已声明完成回到进行中，也不清零，否则"每一轮都声明完成、每一轮都被拒绝、每一轮都没有工具调用"时连续空转永远到不了上限。用户重新提交进行中的同一个目标时，目标的状态前后没有变化，计数却要清零。

#### 7.5.3 本节的决定

| 编号 | 决定 |
|---|---|
| D-38 | 三种熔断的阈值都是 3 次 |

### 7.6 检查点策略

#### 7.6.1 从目标文本推断

创建或替换目标时，从目标文本推断是否采用"在阶段边界暂停"的策略。推断是纯函数，不调用模型。

规则（规格 UC-GL-05）：目标文本**同时**出现以下两类表达，且没有被否定：

| 类别 | 关键词举例 |
|---|---|
| 阶段 | 阶段、批次、模块、里程碑、checkpoint |
| 暂停或检查 | 暂停、停下来、检查、确认 |

否定的例子："不用确认""不需要停下来""no need to"。否定词的例子：不用、不需要、无需、不必、no need to、don't。

中英文都要识别，英文不区分大小写。

**否定怎样判定。** 否定词只作用于它附近的关键词：

- 否定词只否定"暂停或检查"类的关键词，不否定"阶段"类的关键词。
- 距离从否定词的末尾算到关键词的开头。中文关键词之前的 8 个字符之内有否定词结束时，这个关键词不算数；英文关键词的这个距离是 12 个字符。
- 每个关键词单独判断。否定词不延伸到更远的关键词：一句话里有一个"暂停或检查"类关键词没有被否定，策略就成立。
- 否定词在关键词之后出现时不影响这个关键词。
- 弯撇号与直撇号按同一个字符处理：`don’t` 与 `don't` 的意思相同，输入法常常输出前者。

这个判定只看距离，不理解句意，有两个已知的局限：

- "不用在每个阶段结束后停下来确认"：按意思没有要求暂停，但"确认"离"不用"11 个字符，超出了 8 个字符的范围，没有被否定。目标文本因此被推断为采用这个策略。
- "不用停下来检查，但要确认结果"：后半句是肯定的请求，但"确认"紧随其前，落在了否定词的范围里，被算成否定的。

两种情况下的推断都与句子的意思相反。这是只按距离判定的已知局限。

#### 7.6.2 用途

检查点策略影响两处：

- 续推消息的运行规则里说明可以在阶段边界暂停。
- 暂停验证器的提示词里说明在阶段边界暂停是允许的。

它不提供显式的配置项，只能从目标文本推断。

#### 7.6.3 本节的决定

| 编号 | 决定 |
|---|---|
| D-39 | 检查点策略只从目标文本推断 |

### 7.7 这一章的待确认事项

#### Q-06 评估器超时

- **编号**：Q-06
- **状态**：已确认。超时 60 秒，调用方式参考 auto 权限分类器
- **问题**：评估器和暂停验证器的模型调用，超时设为多少？怎样调用小模型？
- **结论**：等待上限 60 秒。调用方式沿用 auto 权限分类器的做法，见 7.1 节。
- **说明**：超时之后按"评估失败"或"不允许暂停"处理。
- **超时后的状态**：评估超时按评估失败处理，目标回到 `active`，连续评估失败计数加一。

#### Q-16 空转的判定是否包含文件变更

- **编号**：Q-16
- **状态**：已确认。只看工具调用
- **问题**："空转"的判定是否需要另外检查文件变更？
- **规格原文**："本轮无工具调用且无代码/文件变更"。
- **结论**：只检查工具调用数是否为 0。
- **原因**：没有工具调用就不会产生文件变更，两个条件里前者蕴含后者。
- **例外**：子代理或钩子在主模型没有调用工具的情况下修改了文件。这种情况在本设计里不算，因为 goal 层不跟踪子代理和钩子的副作用。

## 8 工具

### 8.1 两个模型工具

| 工具 | 入参 | 行为 |
|---|---|---|
| `get_goal` | 无 | 返回当前目标；没有目标时返回空 |
| `update_goal` | `status`（`complete` 或 `paused`）、`reason`（可选） | `complete`：把目标写成 `complete`，等待评估。`paused`：必须带非空理由，把目标写成 `paused`，等待验证 |

模型没有 `create_goal` 这个工具。目标只能由用户通过 `/goal` 命令或 HTTP 接口创建。规格把 `create_goal` 列为目标工具之一，本设计与它不同，见 第 1 章 的 S-04。

模型能做的只有查看目标、声明完成、请求暂停。创建、恢复、修改、清除目标，只有用户能做。参考实现同样不向模型提供 `create_goal`。

#### 8.1.1 本节的决定

| 编号 | 决定 |
|---|---|
| D-40 | 模型只能查看目标、声明完成、请求暂停。创建、恢复、修改、清除只有用户能做 |

#### 8.1.2 `update_goal` 的返回

工具的返回内容包含目标当前的状态和预算情况（预算、已用、剩余）。模型据此知道剩余额度。

#### 8.1.3 子代理会话里的调用

子代理会话里两个工具都不可见（见 8.2 节）。如果模型仍然调用了它们，工具读写的是子代理会话自己的目标，不影响父会话的目标。

**工具不能判断自己是否在子代理会话里。** 工具执行接口只向工具暴露调用方的会话标识和代理标识，没有父代理的信息，所以"在子代理会话里调用时返回错误"无法在工具里实现。

实际的保护有两层：

- 工具名单的隐藏：组装模型请求之前，从子代理会话的工具名单里去掉这两个工具（见 8.2 节）。模型看不到它们，正常情况下不会调用。
- 续推判断的第 1 项：子代理会话不续推，也不改动目标（见 4.2 节）。

子代理会话通常没有自己的目标。模型在这种会话里调用 `update_goal` 时，工具返回"没有目标"，不做任何修改。

**工具写入没有生效时。** 模型调用了 `update_goal(complete)` 或 `update_goal(paused)`，但这次写入没有成功（目标被别人改过，写入被拒绝；或者写入失败）。工具向模型报告错误，目标的状态没有变化。

这种情况下，Run 结算时目标的状态不是 `complete` 或 `paused`，评估器和暂停验证器都不会被调用。这与"模型没有声明完成"的表现相同。本设计接受这个结果，不在内存里另外记录"模型这一轮声明过"。原因：工具已经把失败告诉了模型，模型可以在这一轮重试；如果另记一份状态，就出现了第二份需要与目标状态保持一致的数据。

### 8.2 工具的可见性

#### 8.2.1 规则

| 会话情况 | 两个目标工具是否对模型可见 |
|---|---|
| 交互式会话（有用户在终端前） | 可见，从会话开始就可见 |
| 子代理会话 | 不可见 |
| 无人值守任务的会话 | 不可见 |

交互式会话里没有目标时，工具同样可见。此时调用它们只会返回"没有目标"，没有副作用。

#### 8.2.2 为什么交互式会话里始终可见

目标只能由用户创建，所以不存在"模型擅自创建目标"的问题。会话里没有目标时，这两个工具只是返回"没有目标"。始终可见还有一个好处：goal 不需要记录"这个会话有没有用过 goal"。

#### 8.2.3 实现方式

`pre/context` 是一个 waterfall 事件（`ContextPreContextEvent`）。它在组装模型请求之前发布，载荷里带有这次请求的消息和工具名单。每个监听器都能修改载荷，再把修改后的载荷交给下一个监听器。所有监听器都被调用之后，系统用最终的载荷组装请求。

goal 用 `mapper` 监听器注册。它在收到的工具名单上去掉两个目标工具，然后把载荷交给下一个监听器：

```rust
Listener::<ContextPreContextEvent>::mapper(move |_, mut payload| {
    if !goal_tools_visible(&payload) {
        payload.tools.retain(|tool| !GOAL_TOOL_NAMES.contains(&tool.name.as_str()));
    }
    Ok(payload)
})
```

这种方式下，其他插件对工具名单的修改都会保留。

> **当前实现的状态：按上面的方式写出的监听器不改变发给模型的工具名单，子代理会话里两个目标工具仍然可见。**
>
> session-management 发布 `pre/context` 时，先把组装好的请求放进载荷，再发布事件；事件结束后它只把**决策里的覆盖项**（`tools_override` 等）应用到请求上，不读取监听器改写之后的载荷。`mapper` 监听器对载荷的改写只传给下游的订阅方（`session-management/src/codeagent/context/hooks.rs` 的 `decide`、`request.rs` 的 `apply_pre_context`）。所以 8.2.3 节的监听器目前只在“下游监听器看到的工具名单”上生效，模型请求里的工具名单没有变化。
>
> 影响：D-42（子代理会话里目标工具不可见）目前没有实现。子代理会话的 Run 结束时仍然不续推（见 4.2 节），所以子代理会话不会推进目标；但子代理会话里的模型能调用 `get_goal` 读到目标，也能用 `update_goal` 声明完成或请求暂停。
>
> 待修复：把监听器改成先调用下游、再在决策里设置 `tools_override`（下游名单减去两个目标工具）。修复时 8.2.3、8.2.4、D-41、Q-18 的表述要一起更新，测试要断言组装后的请求里的工具名单。

#### 8.2.4 关于这个事件的现状

`pre/context` 由 session-management 插件发布。契约里注明它通过 waterfall 发布，session-management 现在也是这样发布的（Core 的提交 `3107dafa`），所以 `mapper` 监听器直接生效，不需要别的准备。

在这之前，session-management 发布它时用的是"取第一个回复"的方式，`mapper` 监听器不会被调用。goal 只注册 `mapper` 这一种监听器，没有为那种发布方式另做兼容。

Core 里目前没有其他业务插件修改 `pre/context` 载荷里的工具名单，只有 session-management 自己的测试用到这个事件。

#### 8.2.5 判断是哪一种会话

`PreContextPayload` 里没有实例信息。可用的字段是 `query_source`：上下文组装时，`query_source` 的值是 `subagent` 或 `main`（`agent-runtime/src/v2/loop_runtime/phases/context_assembly.rs:24-28`）。

| `query_source` | 结论 |
|---|---|
| `subagent` | 子代理会话，工具不可见 |
| 其他 | 交互式会话，工具可见 |

无人值守任务的会话目前也带 `main`。在接入无人值守模式（N3）之前，这类会话里的目标工具同样可见，与交互式会话相同。

#### 8.2.6 本节的决定

| 编号 | 决定 |
|---|---|
| D-41 | 目标工具经 `pre/context` 的工具名单修改来隐藏。goal 用 `mapper` 监听器，只做删减，不影响其他插件的修改。**尚未实现**，见 8.2.3 节的说明 |
| D-42 | 子代理会话里目标工具不可见 |

### 8.3 工具的注册

两个工具注册到工具运行时。注册方式与同域的 `agent-coordination` 插件相同：

- 用一个注册所有者和一个来源标识。
- 注册回执保留，插件代次退出时按回执注销并等待在途调用结束。

工具通过工具执行接口取得当前会话的标识，再用 goal 的业务接口读写目标。

工具注册在根作用域。组装模型请求时列出的工具名单不分实例（`tool-runtime/src/plugin/catalog.rs:66-77`，调用方的实例标识取的是会话标识），所以目标工具对所有会话可见，由 8.2 节的可见性监听器按会话类型隐藏。

### 8.4 模型声明完成之后

模型调用 `update_goal(complete)` 之后，这一轮还没结束。工具的返回内容里提示模型：目标已标记为完成，等待评估；结束本轮前向用户说明做了什么、还有什么没有验证。

评估在 Run 结算时进行，见 第 7 章。

### 8.5 这一章的待确认事项

#### Q-17 模型能否创建目标

- **编号**：Q-17
- **状态**：已确认。模型不能创建目标
- **问题**：模型能不能自己创建目标？
- **结论**：不能。模型没有 `create_goal` 这个工具，目标只能由用户创建。这与参考实现一致。
- **连带的变化**：`get_goal` 和 `update_goal` 在交互式会话里始终可见，不再要求用户先用过 goal。见 8.2 节。

#### Q-18 `pre/context` 的分发方式

- **编号**：Q-18
- **状态**：已确认。按 waterfall 设计
- **问题**：`pre/context` 用 waterfall 发布，每个插件对工具名单的修改都生效。goal 按这种方式设计。
- **结论**：goal 用 `mapper` 监听器，在收到的工具名单上删掉目标工具，再把名单交给下一个插件。
- **范围**：session-management 发布这个事件的方式曾经不是 waterfall，`mapper` 监听器不会被调用。这个发布方式已经改成 waterfall（Core 的提交 `3107dafa`），不再阻塞 goal 的实现。见 8.2.4 节。

## 9 命令与 HTTP

### 9.1 共用的业务接口

`/goal` 命令和 HTTP 接口做的是同一组操作。两者都调用 goal 的业务接口，业务接口负责校验和状态迁移。这样两条入口的行为一致。

业务接口由 goal 发布为一个 Cordis 服务，服务名是 `codeagent.execution.goal`。本仓内的其他插件和界面适配代码通过它使用 goal，不经过 HTTP。

这个服务提供下列方法。每个方法都接收会话标识，并返回操作之后的完整目标：

| 方法 | 作用 |
|---|---|
| `get_goal` | 读取当前目标。没有目标时返回空 |
| `set_goal` | 创建目标，或按替换确认流程替换目标 |
| `confirm_replacement` | 确认执行等待中的替换 |
| `set_budget` | 设置或清除预算 |
| `pause_goal` | 暂停目标 |
| `resume_goal` | 恢复目标 |
| `clear_goal` | 删除目标和待替换记录 |

`/goal` 命令、HTTP 接口和两个模型工具都调用这些方法。校验、状态迁移、写入元数据、发布目标更新事件都在这一层完成。需要启动 Run 的操作也由这一层直接向 Runtime 提交输入（见 9.2.2 节）。

这个服务是本仓内部使用的接口，不属于对外发布的稳定接口，其他仓库的代码不应依赖它。对外稳定的是 HTTP 接口和事件。

### 9.2 `/goal` 斜杠命令

#### 9.2.1 语法

命令只注册一个，名字是 `goal`，命令本身没有别名。下表是它的 10 种写法，与参考实现（CodeAgent TS 仓的 `src/commands/goal/index.tsx`）一致。

| 输入 | 作用 | 返回给用户的内容 |
|---|---|---|
| `/goal`、`/goal show`、`/goal status` | 查看当前目标。三种写法作用相同 | 状态、已用时长与 token、预算、最近一次评估的结果和理由。没有目标时说明当前没有目标 |
| `/goal <目标文本>` | 没有目标或目标已完成时创建目标；已有未完成的目标且文本不同时进入替换确认流程；文本相同时更新现有目标（见本节“重新提交相同的目标”） | 目标已创建、目标已更新，或者提示需要确认替换 |
| `/goal --tokens <预算> <目标文本>` | 作用同上一行，并把预算设置成给出的值 | 同上一行 |
| `/goal --confirm <目标文本>` | 确认替换目标 | 目标已替换 |
| `/goal --confirm --tokens <预算> <目标文本>` | 确认替换目标，并设置预算 | 目标已替换 |
| `/goal budget <预算>` | 设置或修改预算。可以把 `budget_limited` 的目标恢复为 `active` | 预算已设置 |
| `/goal budget clear` | 清除预算。效果同上一行的恢复 | 预算已清除 |
| `/goal pause` | 暂停。只有 `active` 的目标可以暂停 | 目标已暂停 |
| `/goal resume` | 恢复。只有 `paused` 的目标可以恢复 | 目标已恢复 |
| `/goal clear` | 删除目标和待替换记录 | 目标已删除 |

参考实现里还有另外几个别名（`--token-budget`、`budget none`、`budget off`），本设计不提供。

预算支持 `100k`、`1.5m` 这样的写法。

**重新提交相同的目标。** 已有未完成的目标时，提交与它相同的目标文本属于更新现有目标，不新建目标：

- 目标是 `paused` 时回到 `active`，等于一次恢复，会启动 Run。
- 目标是 `budget_limited` 时，给出的预算高于已用 token 才回到 `active` 并启动 Run；否则保持 `budget_limited`，只改了预算。
- 目标是 `active` 时只改预算，不启动 Run。
- 两个连续计数清零。

不带 `--tokens` 表示不改动现有的预算，目标保留原来的预算。要清除预算用 `/goal budget clear`。新建目标时没有可以沿用的预算，不带 `--tokens` 就是没有预算。

没有"修改目标文本"的专门写法。修改目标的做法是提交一个新的目标文本，然后确认替换。

**写法不认识时**返回一句说明和用法示例，不做任何修改。例如 `--confirm` 后面没有跟目标文本、`pause` 后面带了多余的参数，或者预算的写法无法解析。

**替换确认的流程**（命令入口）：

1. 已有未完成的目标时，用户提交一个新的目标文本，例如 `/goal 完成迁移`。
2. 系统保存一份待替换记录，并回复下面这样的提示：

   ```
   Replace the current goal?
   Current: 把 X 迁移到 Y 并跑通测试
   New: 完成迁移
   To confirm replacement, run: /goal --confirm 完成迁移
   To keep the current goal, do not run the confirmation command.
   ```

   这一步不替换目标，也不启动 Run。
3. 用户执行 `/goal --confirm 完成迁移`。系统核对待替换记录存在，并且目标文本、预算、检查点策略都与记录一致，然后执行替换并启动新的 Run。
4. 用户不执行确认命令，则目标保持不变。待替换记录保留，直到用户删除目标，或者提交另一个替换请求。

**状态不符合要求时**返回说明，例如暂停一个不是进行中的目标。命令入口返回的是文字提示，不使用 HTTP 的状态码。

**启动了 Run 时**，回答的末尾是“，已启动一次运行。”。例如：

```
目标已创建：完成迁移，已启动一次运行。
```

**运行没有启动时**，目标已经保存，回答先说保存了什么，再说运行没有启动和原因：

```
目标已创建：完成迁移，但没有启动运行：运行时当前不可用。
```

原因有四种：

| 原因 | 回答里的说法 |
|---|---|
| 装配里没有 Agent Runtime | 运行时当前不可用。 |
| 会话已有的代理实例与目标启动运行所要求的身份不一致（Runtime 返回“配置冲突”，见 9.2.2 节） | 这个会话已有的代理实例与目标启动运行所要求的不一致，请重新打开会话后再试。 |
| 目标写入成功之后、提交输入之前被清除（例如用户从另一个入口清除了它） | 目标刚刚被删除。 |
| Runtime 因为其他原因没有受理这条输入 | 运行时没有受理启动请求。 |

**没有待替换记录时执行 `--confirm`**，或者确认的内容与记录不一致，返回"No pending goal replacement to confirm."，不做任何修改。

#### 9.2.2 哪些操作会启动一次 Run

| 操作 | 是否启动 Run |
|---|---|
| 创建目标 | 是，以一条由 goal 生成的消息作为输入，正文与续推消息相同。目标文本在消息里包装过，不原样提交 |
| 确认替换目标 | 是，以一条同样写法的消息作为输入 |
| 恢复目标 | 是，以一条同样写法的消息作为输入 |
| 重新提交相同的目标文本，目标因此从 `paused` 或 `budget_limited` 回到 `active` | 是，以一条同样写法的消息作为输入 |
| 把 `budget_limited` 的目标提高预算或清除预算 | 是，以一条同样写法的消息作为输入 |
| 暂停、清除、修改预算（目标不是 `budget_limited` 时）、重新提交相同的目标文本但目标的状态没有变化、查询、提交替换请求但尚未确认 | 否 |

这些操作启动的 Run，输入都是一条由 goal 生成的消息，正文与续推消息相同。它们的来源都是 `User`（原因见 4.3 节）：这些输入由 goal 直接提交给 Runtime，不经过续推询问。提交的配置见本节末尾。

恢复目标时需要这条输入的原因：目标是 `paused` 时没有 Run 在进行，需要一条输入来重新开始。

**提交时使用的实例配置。** Runtime 在同一个会话复用实例时，把这次请求的实例配置（`AgentOptions`）合并进实例当前生效的配置（`admission.rs` 的 `merge_options`）：

- 实例标识必须与实例的一致。请求声明了父代理标识时，它也必须与实例的一致。这两种情况不一致时，Runtime 返回"配置冲突"错误。
- 其余字段按"请求里声明了的值覆盖、没有声明的沿用实例原有的值"合并。代理类型、模型、工具名单和来源字段都是这样处理的。

主会话的实例由会话控制接口创建。用户在请求里可以指定代理类型、模型或工具名单，它们随请求成为实例配置的一部分。goal 提交输入时使用的配置是：会话标识作为实例标识，名称为 `main`，其余为空，也就是不声明代理类型、模型、工具名单等。这样既不会与实例的标识冲突，也不会改变用户给这条会话指定的代理类型、模型或工具名单。

正常情况下 goal 的提交不会与实例冲突。如果 Runtime 仍然以"配置冲突"拒绝，这时目标已经创建成功，`/goal` 命令回答运行没有启动和原因（见 9.2.1 节），HTTP 接口返回 409（见 9.3.3 节），都不重试。

**会话正忙时的处理。** Runtime 对运行期间提交的输入，默认是"插队"：它不开启新的 Run，而是在当前 Run 的下一轮注入。goal 启动的 Run 不能被这样处理，所以 goal 每次提交时都把插队开关关掉（`steer = false`）。这条输入会排队，等当前 Run 结束后再执行。

#### 9.2.3 没有会话标识时

斜杠命令的调用上下文里，会话标识是可选的（`SlashCommandContext.session_id` 是 `Option`）。没有会话标识时，`/goal` 无法确定操作哪个会话的目标。

规格对另一种情况有要求：非持久化的会话里，`/goal` 提示"Goals are only available in persistent sessions."。

本设计的处理见 Q-09。

#### 9.2.4 命令的返回

斜杠命令的处理结果有两种：直接展示给用户的文本，或者提交给模型的内容（`SlashCommandResult`）。

`/goal` 的所有子命令都返回文本。需要启动 Run 的操作由 goal 直接调用 Runtime，不经由命令的返回值提交。原因有两条。一是启动 Run 的操作要先写入目标，写入成功之后才提交输入；提交失败时目标已经保存，命令要分别说明这两件事。二是命令入口与 HTTP 入口走同一个业务接口：提交输入时关闭插队开关（`steer = Some(false)`，见 9.2.2 节），会话正忙时这条输入进入排队队列，不插队。输入的来源是 `User`，与 4.3 节对第一轮的说明一致。

### 9.3 HTTP 接口

#### 9.3.1 接口

规格定义的接口是 `POST /session/{sessionID}/goal`。Core 的 HTTP 服务给所有接口加了 `/api/v2` 前缀，所以实际注册的路径是 `POST /api/v2/session/{sessionID}/goal`，只提供这一个版本。请求体是 `GoalActionRequest`：

接口需要登录身份。接口定义里登记的访问范围是 `sessions:write`。

| 字段 | 类型 | 说明 |
|---|---|---|
| `action` | `show`、`set`、`budget`、`pause`、`resume`、`clear` 之一 | 操作 |
| `objective` | 可选字符串 | `set` 时的目标文本 |
| `tokenBudget` | 可选，可以为空 | 预算。`budget` 操作必须带这个字段，传 `null` 表示清除。`set` 操作里这个字段的含义见下文 |
| `confirmed` | 可选布尔 | `set` 时表示这是对替换的确认 |

| `action` 的取值 | 作用 |
|---|---|
| `show` | 返回当前目标 |
| `set` | 创建目标；已有未完成的目标且文本不同时，按确认流程替换；文本相同时更新现有目标 |
| `budget` | 设置或清除预算。必须带 `tokenBudget` 字段：给出预算是设置，传 `null` 是清除 |
| `pause` | 暂停目标 |
| `resume` | 恢复目标 |
| `clear` | 删除目标 |

`action` 的取值由契约类型 `GoalActionRequestAction` 固定为这六种，本设计不新增。接口没有"修改目标文本"的专门操作：客户端修改目标时使用 `set`，文本不同时进入替换确认流程。

**`set` 操作里的 `tokenBudget`。** 目标文本与现有目标相同时，请求里没有 `tokenBudget` 字段表示不改动预算，目标保留原来的预算。请求替换和确认替换按请求的字面内容处理：没有这个字段，新目标就没有预算。这样确认时的请求才与待替换记录一致。无论哪种情况，字段为 `null` 都表示清除预算。

**响应**

成功时返回目标对象（契约类型 `ThreadGoalValue`），主要字段如下：

| 字段 | 内容 |
|---|---|
| `threadId`、`goalId` | 会话标识和目标标识 |
| `objective` | 目标文本 |
| `status` | 目标状态 |
| `tokenBudget`、`tokensUsed` | 预算和已用 token 数 |
| `timeUsedSeconds` | 已用时长 |
| `latestEvaluation` | 最近一次评估的结果和理由，没有评估过时为空 |
| `createdAt`、`updatedAt` | 创建时间和最后修改时间 |

`show` 和 `clear` 在没有目标时返回空（`null`）。需要确认替换时返回 409，错误码是 `session.goal.pending_replacement`，错误信息里带有当前目标、新目标和确认的方式；客户端要显示当前目标时用 `show` 取回。

请求处理前会检查路径中的会话是否存在。合法但不存在的会话对所有 `action` 都返回 404，错误码为
`session.not_found`。已存在但当前进程尚未登记的持久化会话会先恢复，再执行目标操作。

目标写入成功、但运行没有启动时，请求以错误结束，错误信息说明运行为什么没有启动。这时目标已经保存。有一种例外：目标在提交运行之前被清除（例如从另一个入口清除了它）。这时错误信息说明目标已保存但已被清除、没有启动运行，客户端用 `show` 重新读取目标。

#### 9.3.2 操作与状态要求

| 操作 | 要求 | 成功后 |
|---|---|---|
| `show` | 无 | 返回目标 |
| `set`，没有目标或目标是 `complete` | `objective` 非空 | 创建，启动 Run |
| `set`，已有未完成目标，文本相同 | `objective` 非空 | 不新建目标。不带 `tokenBudget` 字段时清除现有预算；目标因此从 `paused` 或 `budget_limited` 回到 `active` 时启动 Run，否则只改预算 |
| `set`，已有未完成目标，文本不同，`confirmed` 为假或未提供 | `objective` 非空 | 写入待替换记录，返回 409（`session.goal.pending_replacement`） |
| `set`，已有待替换记录，`confirmed` 为真 | 四项内容与记录一致 | 执行替换，启动 Run |
| `budget` | 必须带 `tokenBudget`：给出预算是设置，传 `null` 是清除 | 设置或清除预算。`budget_limited` 的目标因此恢复时启动 Run |
| `pause` | 目标是 `active` | 暂停 |
| `resume` | 目标是 `paused` | 恢复，启动 Run |
| `clear` | 无 | 删除目标与待替换记录 |

#### 9.3.3 错误码

HTTP 辅助库里已经为 goal 定义了错误类别，并规定了每个类别允许的状态码（`crates/common/plugin-http/src/api_error.rs:45-51`、`:69-95`）。goal 接口在这些类别外使用稳定的 `session.goal` 错误码命名空间，并保留 3.2 基线中的历史别名。

| 情况 | 错误类别 | 状态码 |
|---|---|---|
| 需要目标的操作（`budget`、`pause`、`resume`）在没有目标时执行。`show` 和 `clear` 不在此列：没有目标时它们返回 `null`，算成功 | `session.goal.not_found` | 404 |
| 需要先确认替换 | `session.goal.pending_replacement` | 409 |
| 确认替换时没有待替换记录，或内容不一致 | `session.goal.no_pending_replacement` | 409 |
| 暂停一个不是 `active` 的目标 | `session.goal.only_active_can_pause` | 409 |
| 恢复一个不是 `paused` 的目标 | `session.goal.only_paused_can_resume` | 409 |
| 对预算触顶的目标恢复，或给出的新预算不高于已用 token | `session.goal.only_paused_can_resume` | 409 |
| 请求没有登录身份 | 不属于 goal 的错误类别，由 HTTP 服务层按通用规则处理 | 401 |
| 合法但不存在的会话 | `session.not_found` | 404 |
| 请求的内容不合规：目标文本为空或超过 4000 个字符；`set` 没有带 `objective`；`budget` 没有带 `tokenBudget`；预算不是正整数 | `session.goal.invalid_request` | 400 |
| 写入时发现目标已被别的写入方改过，或者写入之后被覆盖 | `session.goal.conflict` | 409 |
| 目标已保存，但运行没有启动：会话已有的代理实例与目标启动运行所要求的身份不一致（Runtime 返回“配置冲突”） | `session.goal.conflict` | 409 |
| 目标已保存，但运行没有启动：目标写入之后、提交之前被清除（例如从另一个入口清除了它）。客户端用 `show` 重新读取目标 | `session.goal.conflict` | 409 |
| 目标已保存，但运行没有启动：装配里没有 Agent Runtime | `session.goal.service_unavailable` | 503 |
| 读取或写入目标失败 | `session.goal.server_error` | 500 |
| 目标已保存，但运行没有启动：Runtime 因为其他原因没有受理启动运行的请求 | `session.goal.server_error` | 500 |

响应里另有一个 goal 专用的错误原因（辅助库的 `ApiError::reason()` 返回它），形式是 `session.goal.<错误类别>`。3.2 基线中的 `NoCurrentGoal` 和 `PendingGoalReplacement` 分别使用 `not_found` 和 `pending_replacement` 这两个历史别名，其他类别沿用公共错误类别名。

"没有目标"返回 404。这是现有辅助库的规定：`NoCurrentGoal` 只允许 404。

#### 9.3.4 会话正在运行时

辅助库里还有两个为 goal 定义的类别：`non_persistent_session` 和 `session_running`。它们没有规定状态码。

- `non_persistent_session`：非持久化的会话不能用 goal。
- `session_running`：类别已定义。规格没有说明它在哪种操作上使用。是否在会话运行时拒绝 `set`，见 Q-19。

#### 9.3.5 路由的注册

HTTP 路由由 goal 注册，方式与 `hook-management` 插件相同（它登记的路径是 `/api/v2/hooks`）：

1. 插件声明对 HTTP 服务的可选依赖。
2. 装配时取得路由注册器（`HttpServerService::registrar_for`）。
3. 用注册器登记路径、方法和处理函数。

HTTP 服务缺席时，goal 的其他功能照常工作，只是没有 HTTP 接口。

### 9.4 目标变化的对外通知

#### 9.4.1 事件

规格 F-GL-07 提到事件 `session.goal.updated`："携带目标对象，客户端据此刷新状态"。本设计新增这个事件。

| 项目 | 内容 |
|---|---|
| 事件名 | `session.goal.updated` |
| 内容 | 写入之后的完整目标对象，与 HTTP 接口返回的目标对象是同一种格式 |
| 何时发布 | goal 每次把目标写入会话元数据成功之后 |
| 谁发布 | goal |
| 谁接收 | 客户端。收到后用它刷新界面上显示的目标，不需要再查询 |
| 类型的位置 | Core 的 `crates/core/contracts/goal-contracts/src/lib.rs`：三个载荷类型（`EventSessionGoalUpdated`、`EventSessionGoalUpdatedType`、`EventSessionGoalUpdatedProperties`）和事件标记类型 `SessionGoalUpdatedEvent`（见 9.4.3 节） |

**载荷里的目标对象。** 载荷里是写入之后的完整目标；目标被清除时载荷是 `null`。

对外的目标对象暂时不带版本号（`revision`）。版本号只在 goal 内部用于并发控制（见 5.4 节）：Core 当前依赖的对外数据类型 `ThreadGoalValue` 里没有这个字段，所以事件和 HTTP 响应里的目标对象都没有它。

**类型暂时定义在 Core 里。** 契约仓的 `core-wire` 已经定稿了同名的三个载荷类型，但 Core 当前依赖的 `core-wire` 版本里还没有它们，所以暂时在 `goal-contracts` 里按相同的名称和序列化形状再定义一次。契约合入之后，这三个类型改为从契约仓的 `core-wire` 引入，事件标记类型不变。

#### 9.4.2 发布的时机

以下情况各发布一次：

| 情况 |
|---|
| 用户创建、确认替换、暂停、恢复、清除目标，或设置预算 |
| 模型声明完成，或请求暂停 |
| 评估器或暂停验证器得出结论，目标状态因此变化 |
| 用量核算后写入了元数据 |
| 预算触顶，或熔断让目标暂停 |
| Run 被用户中断或失败，目标转为暂停 |

清除目标时，事件里的目标对象为 `null`。

提交替换请求（写入待替换记录）不发布这个事件，因为目标本身没有变化。

#### 9.4.3 怎样登记这个事件

这个事件在 Core 里分三处登记：

| 位置 | 内容 |
|---|---|
| Core 的 `crates/core/contracts/goal-contracts/src/lib.rs` | 事件的结构和可发布的类型：三个载荷类型（标识、类型、内容），以及实现 `cordis_plugin_sdk::Event` 的事件标记类型 `SessionGoalUpdatedEvent`。Core 原先用来登记会话事件的 `agent-runtime-events` crate 已经删除，所以这个事件不经过它 |
| Core 的 `crates/core/bootstrap/src/service/startup.rs` | 宿主把会话事件转发给客户端的登记表。新事件要加进这张表，否则客户端收不到 |
| Core 的 `crates/core/bootstrap/src/service/public_events.rs` | 宿主的公开事件目录。新的事件类型要登记进去，否则事件总线拒收 |

第一处定义事件，后两处是宿主的登记。后两处是宿主的事件转发表和公开事件目录，不在 Runtime 插件里，不违反"Runtime 不感知 goal"。

**为什么要进对外事件的总类型。** `core-wire` 有一个对外事件的总类型 `Event`（`core-wire/src/events/event/mod.rs`），客户端用它解析服务器推过来的任何事件。新事件如果不加入这个总类型，服务器能发布它，但客户端的 SDK 没有对应的类型，解析时会丢弃或报错。所以契约仓的 `core-wire` 里要有两处改动：

1. 在 `core-wire/src/events/session/` 下新增 `EventSessionGoalUpdated`。
2. 把它加进总类型 `Event`。

这两处改动涉及契约仓的接口定义文件和 SDK。见 11.7 节实施顺序的第 3 步。

#### 9.4.4 本节的决定

| 编号 | 决定 |
|---|---|
| D-46 | 新增事件 `session.goal.updated`，goal 每次写入目标之后发布，内容是写入后的目标对象 |

### 9.5 这一章的待确认事项

#### Q-08 用户可见通知

- **编号**：Q-08
- **状态**：已确认。新增事件
- **问题**：goal 的状态变化（暂停、预算触顶、完成、熔断）是否需要一条面向用户的通知事件？
- **结论**：新增 `session.goal.updated` 事件。做法见 9.4 节。
- **改动**：契约仓新增一个事件类型；goal 在每次写入目标之后发布它。

#### Q-09 没有会话标识时的 `/goal` 命令

- **编号**：Q-09
- **状态**：已确认。提示目标不可用
- **问题**：`/goal` 命令在没有会话标识的调用里如何处理？
- **结论**：只显示一句提示，说明目标只在持久化会话里可用，不做任何修改。
- **规格依据**：2.1.3.5"非持久化会话……直接提示 Goals are only available in persistent sessions."。

#### Q-19 会话运行时的替换请求

- **编号**：Q-19
- **状态**：已确认。不拒绝
- **问题**：会话正在运行时，HTTP 的 `set`（替换目标）是否应当拒绝？
- **结论**：不拒绝。替换会立即生效，进行中的 Run 结束后不再按旧目标续推。
- **原因**：替换操作本身有确认流程保护；运行中替换后，当前 Run 会正常结束，下一次结算按新目标处理。拒绝会让自动化调用方需要额外实现等待逻辑。

## 10 插件结构

### 10.1 位置

goal 是 execution-plans 插件里的一个能力。插件标识是 `execution_plans`，属于 `execution-and-scheduling` 域。

| 内容 | 位置 |
|---|---|
| 插件的 crate，包名 `codeagent-plugin-execution-plans` | `crates/core/plugins/execution-and-scheduling/execution-plans/` |
| goal 的代码 | `crates/core/plugins/execution-and-scheduling/goal/` |

goal 目录下没有 `Cargo.toml`。它的代码通过模块路径挂进 execution-plans 的 crate。编译出来只有一个 crate。

execution-plans 目录是这个插件的 crate：里面有插件身份、Cordis 入口和插件自己的测试。插件目前交付的能力是 goal，计划功能还没有实现。

### 10.2 目录结构

goal 的源码是平铺的一个模块列表，每个模块对应一项职责。下面是实际的目录结构：

```
crates/core/plugins/execution-and-scheduling/
├── execution-plans/
│   ├── Cargo.toml
│   ├── src/
│   │   ├── lib.rs                  # 对外导出
│   │   ├── descriptor.rs           # 插件身份
│   │   ├── plugin.rs               # Cordis 入口：依赖声明、装配、清理
│   │   └── plugin/
│   │       └── factory.rs          # 装配方
│   └── tests/
│       ├── plugin.rs               # 插件级测试
│       ├── contract.rs             # 契约级测试
│       ├── goal_*.rs               # goal 的集成测试，每个源码模块各有一个
│       ├── unit/
│       │   └── state.rs            # 状态迁移的单元测试
│       └── support/                # 假服务与测试基座
└── goal/
    └── src/
        ├── mod.rs                  # goal 的入口，被 execution-plans 的 lib.rs 引用
        ├── state.rs                # 目标对象与状态迁移（纯函数）
        ├── store.rs                # 读写会话元数据
        ├── wire.rs                 # 内部对象与对外类型的转换；从目标文本推断检查点策略
        ├── service.rs              # 业务接口 GoalService
        ├── accounting.rs           # 用量与预算的判定（纯函数）
        ├── clock.rs                # 取当前时间
        ├── prompt.rs               # 续推消息与不可信数据的包装
        ├── evidence.rs             # 从会话消息构造证据
        ├── format.rs               # 状态文本与替换确认提示
        ├── continuation.rs         # 续推判断与两个监听器
        ├── model_text.rs           # 调用小模型
        ├── evaluation.rs           # 评估器、暂停验证器、熔断判定
        ├── tools.rs                # get_goal、update_goal
        ├── visibility.rs           # pre/context 的 mapper 监听器：子代理会话里隐藏目标工具
        ├── events.rs               # 目标更新事件 session.goal.updated
        ├── command.rs              # /goal 命令
        └── http.rs                 # HTTP 路由
```

goal 目录下没有 `tests/`。仓库规则要求测试放在 crate 的 `tests/` 目录下，而 goal 的源码是通过模块路径挂进 execution-plans 这个 crate 的，所以 goal 的测试放在 `execution-plans/tests/` 下，文件名以 `goal_` 开头。

各模块的分工：

| 模块 | 职责 |
|---|---|
| `state`、`accounting`、`wire` 里的推断、`prompt`、`evidence`、`format` | 只做计算的纯函数，不读时钟、不访问存储、不调用模型 |
| `store` | 目标与待替换记录在会话元数据里的读写 |
| `service` | 业务接口：校验、状态迁移、用量累加、写入元数据，以及只在进程内保留的辅助状态 |
| `continuation` | 续推判断（纯函数 `decide`）和两个监听器：续推询问、每个 Turn 结束后的用量核算 |
| `evaluation` | 评估器与暂停验证器的模型调用，把结论应用到目标上的纯函数，模型输出的解析 |
| `model_text` | 一次旁路模型调用的适配 |
| `tools`、`visibility` | 两个模型工具，以及按会话类型隐藏它们的监听器 |
| `events` | 目标更新事件：把业务接口的"目标已写入"通知发布为 `session.goal.updated` |
| `command`、`http` | `/goal` 命令和 HTTP 路由 |

### 10.3 门禁脚本的要求

| 脚本 | 对本设计的要求 |
|---|---|
| `check_ssot_layout.py` | 清单里 `execution_plans` 从预留改为已交付。它的目录是 execution-plans，包名是 `codeagent-plugin-execution-plans`，目录下有 `src/plugin.rs`、`src/descriptor.rs`、`tests/plugin.rs`、`tests/contract.rs` 和一个装配方文件。清单总数保持 57 |
| `check_ssot_layout.py` | 同一个脚本还要求预留的能力恰好 6 个（`check_ssot_layout.py:51`，上一次有插件从预留转为交付时把这个数从 7 改成了 6）。`execution_plans` 转为交付后是 5 个，所以这一行要同时改成 5，否则脚本报错 |
| `generate_core_plugin_catalog.py --check` | 插件清单有一份生成的目录文件（`core-plugin-catalog`）。清单改动后要重新生成它，不能手工修改。这一步在门禁配置里（`bot-gate.toml:47`） |
| `check_ssot_layout.py` | 已交付插件的目录下不能再嵌套别的 `Cargo.toml`。goal 目录在 execution-plans 目录之外，满足这一条 |
| `check_plugin_boundaries.py` | 它用 `cargo metadata` 列出工作区成员，逐个核对包名和插件标识。goal 目录不是工作区成员，不会被单独核对 |
| `check_test_layout.py` | `src/` 下不能有测试代码，测试放在 crate 的 `tests/` 下 |

关于最后一条：goal 的测试文件不在 goal 目录里，而是放在 execution-plans 的 `tests/` 下，文件名以 `goal_` 开头（见 10.2 节）。这样 Cargo 按常规方式发现它们，布局脚本也接受，不需要另外的安排。

### 10.4 依赖

插件之间不能互相依赖实现，只能依赖契约和插件 SDK（`docs/plugin-boundaries.md`）。goal 用到的依赖：

| 依赖 | 用途 |
|---|---|
| `agent-runtime-contracts` | 续推询问的事件类型、`RunReport`、`InputOrigin`、Runtime 的服务接口 |
| `context-management-contracts` | 目标类型、会话元数据接口、`pre/context` 事件 |
| `tool-execution-contracts` | 工具注册 |
| `model-access-contracts` | 调用小模型 |
| `model-selection-contracts` | 按角色查询要用的模型 |
| `core-contracts` | 会话标识、模型角色等基础类型 |
| `core-wire` | HTTP 的请求与响应类型，事件载荷里的目标对象 |
| `goal-contracts` | 目标更新事件的载荷类型和事件标记类型（见 9.4.1 节） |
| `skill-command-contracts` | 斜杠命令的注册接口 |
| `core-runtime-services` | HTTP 服务的接口 |
| `agent-plugin-http` | HTTP 路由注册与错误类型 |
| `core-plugin-catalog` | 查询本插件的描述符 |
| `cordis-plugin-sdk` | 插件 SDK |

这些依赖写在 execution-plans 的 `Cargo.toml` 里。

不得依赖 `agent-runtime`、`session-management`、`tool-runtime`、`http-server`、`slash-command` 这些插件的实现 crate。goal 通过它们发布的服务和事件与它们交互。

调用小模型的方式沿用 auto 权限分类器的做法（见 第 7 章 7.1 节）。分类器的调用代码在 permission 插件里，goal 不能依赖那个插件，需要在 goal 里按同样的方式写一份。两份代码的接口保持一致。

### 10.5 装配与清理

#### 10.5.1 装配顺序

execution-plans 插件的 `apply` 按固定顺序执行，任何一步失败都不留下装配了一半的状态：

1. 解析必需服务。任何一个缺席即失败。
2. 解析可选服务。
3. 发布 goal 的业务服务。
4. 登记三个事件监听器：Turn 用量核算、续推询问、工具可见性（`pre/context`）。
5. 注册两个工具，保留注册回执。
6. 注册 `/goal` 命令（斜杠命令服务在位时）。
7. 注册 HTTP 路由（HTTP 服务在位时）。
8. 登记一个清理动作。

#### 10.5.2 清理

插件代次退出时按相反顺序清理：

1. 注销两个工具，并等待已经在执行的工具调用结束。
2. 三个事件监听器随插件代次自动撤销，不需要单独处理。
3. 清空内存里的辅助状态。

清理的各步互相隔离：一步失败只记日志，后面的步骤照常执行。

#### 10.5.3 本节的决定

| 编号 | 决定 |
|---|---|
| D-43 | goal 只依赖契约与插件 SDK |
| D-44 | HTTP 路由与 `/goal` 命令由 goal 注册，对应服务缺席时该入口关闭 |

### 10.6 宿主挂载与重新挂载

execution-plans 插件由宿主的启动代码挂载。挂载函数是 `crates/core/bootstrap/src/service/runtime_plugins.rs` 里单独的 `mount_execution_plans`；它在 `serve_inner` 里 HTTP 服务发布之后被调用，所以目标的路由能登记上。

挂载方式与 `mount_agent_coordination` 相同：

- 先确认工具运行时在册（只读恢复时它已经退役，其余必需依赖同样不在）。不在时记一条警告并跳过。其余三个必需依赖由插件的依赖声明检查，缺席时挂载失败。
- goal 的服务已经发布时直接返回。对话运行时会因为模型服务重新发布而重新挂载，依赖它的插件已经随代次重启。

重新挂载时，内存里的辅助状态会清空：

| 状态 | 清空后的影响 |
|---|---|
| "本进程已激活"的标记 | 清空。重启保护重新生效：下一次续推被跳过，等用户输入，或者等用户创建、替换、恢复目标 |
| 已消耗的 Turn 数（无人值守） | 清空。无人值守的轮数上限从头计算 |

最后一行是一个已知缺口，见 Q-20。

### 10.7 这一章的待确认事项

#### Q-01 插件归属

- **编号**：Q-01
- **状态**：已确认。插件标识是 `execution_plans`，goal 的代码放在自己的目录里
- **问题**：goal 在插件清单里如何登记，代码放在哪里？
- **结论**：goal 是 execution-plans 插件里的一个能力。清单里把预留的 `execution_plans` 改为已交付，不新增标识，清单总数保持 57。
- **代码的位置**：goal 的代码放在 `execution-and-scheduling/goal/` 下，作为 execution-plans 这个 crate 的一部分。目录结构见 10.1 节和 10.2 节。
- **为什么没有放进 execution-plans 目录**：这样计划和 goal 两块代码在目录上分开，以后给 execution_plans 增加计划功能时，两边各管各的。

#### Q-20 无人值守轮数在重新挂载后的计算

- **编号**：Q-20
- **状态**：已确认。本轮不持久化
- **问题**：对话运行时重新挂载后，无人值守模式下已消耗的 Turn 数清零，轮数上限会重新计算。是否需要把它持久化？
- **结论**：本轮不持久化。无人值守模式的入口本身属于 N3，本轮不接线；接入 `-p` 时再把这个数放进目标对象。
- **影响**：重新挂载在一次无人值守任务的执行期间很少发生（它发生在模型服务重新发布时）。发生时，这个任务的轮数上限实际上被放宽了一次。

## 11 验证与实施

### 11.1 验证的层次

| 层 | 验证什么 | 位置 |
|---|---|---|
| 纯函数 | 状态迁移、续推决定、预算判定、熔断计数、证据截断、检查点策略推断、预算写法的解析 | goal 的单元测试 |
| Runtime 的结算流程 | 三段结构的各种场景 | `agent-runtime/tests/` |
| goal | 续推监听器与各种假服务的配合 | goal 的集成测试 |
| 入口 | 命令解析与 HTTP 的状态码 | goal 的集成测试 |
| 门禁脚本 | 插件边界、清单、测试文件布局 | 三个脚本 |

goal 的测试文件放在 execution-plans 的 `tests/` 下，文件名以 `goal_` 开头（见 10.2 节）；纯函数的单元测试在它下面的 `unit/` 里。

### 11.2 Runtime 的测试

这些测试放在 `agent-runtime` 插件里，验证 第 3 章 描述的行为。写法沿用现有的受控假 Loop：测试拿到每次 Run 的控制句柄，调用 `complete()` 让这次 Run 结束（参照 `tests/runtime.rs:1021` 的 `leftover_steer_input_starts_the_next_run`）。

| 场景 | 验证 |
|---|---|
| 没有插件监听续推询问 | 事件序列与现在相同：`session.completed`、`session.state_changed`、`session.idle`（参照 `tests/runtime.rs:1008-1011`） |
| 监听器返回续推 | 新的 Run 启动，它的输入是监听器给出的内容；两次 Run 之间没有 `session.idle`，对外状态没有变化 |
| 监听器返回不续推 | 与第一行相同 |
| 监听器返回错误 | 按不续推处理，不留下故障 |
| 询问期间提交输入 | 输入入队；续推被放弃；用户的输入作为下一次 Run 执行 |
| 询问期间调用中止 | 返回 `Accepted`；续推被放弃；令牌被取消 |
| 询问期间开始关闭 | 续推被放弃 |
| 本次 Run 失败 | 发布续推询问；排队输入按"未处理"结算（与现在相同） |
| Loop 创建失败，或 worker 出错 | 不发布续推询问。Loop 创建失败时，只有这次 Run 按启动失败结算，实例不进入故障，后面的输入照常执行；worker 出错时实例记为故障，排队输入按"故障"结算 |
| 本次 Run 被用户中断 | 发布续推询问，输入里的中止标记为真 |
| 排队队列非空 | 不进入占位；执行排队输入 |
| 续推输入的写入 | 续推消息写入会话时带来源标记；没有会话服务时进入请求消息 |
| 按 Run 的限额 | 设置了限额的 Run 用设置的值；没有设置的 Run 不设上限 |
| Turn 级用量 | `AfterTurnEnd` 的载荷带有该 Turn 的用量和累计用量 |
| 轮间通知 | 设置了通知后，下一个 Turn 开始前会话里多一条带来源标记的消息；没有设置时不多出消息；设置通知的 Turn 是最后一个 Turn 时不写入 |

### 11.3 goal 的测试

goal 的测试用契约级的假服务，不依赖真实的 Runtime、会话和模型服务。假服务需要提供：

| 假服务 | 行为 |
|---|---|
| 会话元数据 | 内存里的键值存储 |
| 模型调用 | 返回预设的评估结论 |
| Runtime | 记录被提交的输入 |
| 工具运行时 | 记录注册的工具 |

参照 `agent-coordination/tests/support/` 的写法。

#### 11.3.1 续推决定

对 第 4 章 4.2 节的每一行各有一个测试：

| 场景 | 期望 |
|---|---|
| 子代理会话 | 不续推 |
| 没有目标 | 不续推 |
| 重启后，续推触发的 Run 结算 | 不续推 |
| 重启后，用户输入触发的 Run 结算 | 续推 |
| 用户输入触发的 Run 结算 | 结算时把目标标记为已激活 |
| 重启后，用户输入触发的 Run 续推之后，那次续推 Run 的结算 | 续推。上一次结算已把目标标记为已激活 |
| 重启后，用户创建目标时提交的第一条输入结算 | 续推。创建时已把目标标记为已激活 |
| 用户在询问期间按中断 | 目标转 `paused`，不续推 |
| Run 执行期间被用户中断 | 目标转 `paused`，不续推 |
| Run 失败（`Failed`） | 目标转 `paused`，不续推 |
| Run 因达到轮数上限而停止（`Stopped`） | 目标转 `paused`，不续推 |
| Run 因上下文超出模型容量而停止（`Stopped`） | 目标转 `paused`，不续推 |
| Run 正常结束（`Completed`）且模型没有声明完成 | 续推。正常结束不属于第 6 步 |
| 目标不是 `active` | 不续推 |
| 预算触顶 | 目标转 `budget_limited`，不续推 |
| 模型声明完成，评估通过 | 目标保持 `complete`，不续推 |
| 模型声明完成，评估未通过 | 目标回到 `active`，续推消息里带着评估理由 |
| 模型声明完成，评估判定阻塞 | 目标转 `paused`，不续推 |
| 模型声明完成，评估失败 | 目标回到 `active`，连续失败计数加一，续推 |
| 模型声明完成，评估超时 | 按评估失败处理 |
| 连续失败达到 3 次 | 目标转 `paused`，不续推 |
| 模型没有声明完成 | 续推，不调用评估器 |
| 暂停请求通过验证 | 目标保持 `paused` |
| 暂停请求未通过验证 | 目标回到 `active` |
| 无人值守，剩余轮数用完 | 不续推 |
| 无人值守，有剩余轮数 | 续推决定带上下放的限额 |

#### 11.3.1.1 完整产品链路 E2E

除了使用契约级假服务的插件测试，`apps/server/tests/goal_end_to_end.rs` 还覆盖完整产品装配：

- 通过 HTTP `POST /api/v2/session/{sessionID}/goal` 创建目标并启动真实 Agent Runtime；
- 本地回环的 Chat Completions 模型先返回 `update_goal(complete)` 工具调用，真实工具运行时写入完成后，第二轮模型请求拿到工具结果；
- Run 结算时由真实 `ModelGoalEvaluator` 发起无工具模型请求，评估器返回 `satisfied`；
- 断言 Goal 最终为 `complete`、`turnsEvaluated = 1`、`latestEvaluation.result = satisfied`，并检查 SSE 的 `session.status`（busy → idle）与 `session.goal.updated` 事件以及会话历史里的 `update_goal` 完成记录。

模型只指向测试内启动的 `127.0.0.1` fake Chat Completions server，不请求外部真实模型。回归测试 `first_usage_accounting_for_a_run_keeps_its_completion_declaration` 固定“同一 Run 先声明完成、后首次核算用量”的顺序，防止 `add_usage` 误清完成声明导致评估器被跳过。

#### 11.3.2 其他

| 场景 | 期望 |
|---|---|
| 工具可见性：交互式会话 | 工具名单里有 `get_goal` 和 `update_goal` |
| 工具可见性：子代理会话 | 工具名单里没有目标工具 |
| 工具可见性：另一个插件也修改工具名单 | 两个插件的修改都生效 |
| 第一轮发给模型的输入 | 目标是原文用户消息，且写入会话时带 `is_mute`；完整 goal 上下文是一条 `goal_context` 静音附件。来源是 `User`，不带系统来源标记 |
| 目标文本里含有与包装标签相同的文字 | 标签不会被提前结束，模型看到的仍是一条完整的目标 |
| 创建目标时提交输入 | 提交之前目标已被标记为已激活 |
| 模型调用 `update_goal(paused)` 不带理由 | 返回错误 |
| 模型调用 `update_goal` 时没有目标 | 返回错误 |
| 评估器与暂停验证器的用量 | 不计入目标用量 |
| 目标的写入被覆盖 | 写入方发现并放弃 |
| 目标写入之后 | 发布了目标更新事件，内容是写入后的目标 |
| 清除目标之后 | 发布了目标更新事件，内容为空 |

### 11.4 入口的测试

| 场景 | 期望 |
|---|---|
| `/goal` 的每种写法 | 解析出正确的操作和参数。包括 `show`、`status` 两个别名和 `--confirm` |
| `/goal` 的写法无法识别 | 返回一句说明和用法示例，不做任何修改 |
| `--confirm` 没有待替换记录，或内容与记录不一致 | 返回"No pending goal replacement to confirm."，不做任何修改 |
| 预算写法 `100k`、`1.5m` | 解析为对应的整数 |
| 替换确认的四条路径 | 直接创建；文本相同则更新；文本不同则写入待替换记录，并给出带 `--confirm` 的确认命令；确认后替换 |
| 创建目标后提交给 Runtime 的输入 | 目标原文作为静音输入；包装过目标文本的 goal 上下文作为静音附件写入会话，插队开关关闭 |
| HTTP 的六个操作 | 返回正确的目标或状态码 |
| 没有目标时的 `show` | 返回空（`null`）。需要目标的操作在没有目标时才是 404 |
| 暂停一个不是 `active` 的目标 | 409 |
| 目标文本为空 | 400 |

### 11.5 门禁脚本

| 脚本 | 检查什么 | 本设计的应对 |
|---|---|---|
| `check_plugin_boundaries.py` | 插件之间不互相依赖实现 | goal 只依赖契约与插件 SDK |
| `check_ssot_layout.py` | 插件清单与目录一致；必备文件齐全 | 清单里 `execution_plans` 改为已交付；execution-plans 目录里备齐必备文件 |
| `check_test_layout.py` | 测试文件位于发现目录 | `src/` 下没有测试代码 |

另外需要通过 `cargo check --workspace --all-targets --locked`。

### 11.6 风险

| 风险 | 影响 | 应对 |
|---|---|---|
| 结算流程的改动影响现有行为 | 所有 Run 的结算都经过这段代码 | 没有监听器时结算流程不变，并有测试固定事件序列 |
| `LoopInput` 和 `RunAgentRequest` 加字段 | 用结构体字面量构造它们的地方编译失败 | 生产代码共 7 处，逐个补上字段；见 第 2 章 8.3 节 |
| 契约仓与 Core 仓需要按顺序更新 | 两个仓库同时不可编译 | 按 11.7 节的顺序，每一步完成后两个仓库都能编译 |
| 评估器耗时长 | 续推之间有一分钟以内的等待，期间没有输出 | 等待上限 60 秒（Q-06） |
| 用量写入过于频繁 | 元数据写入压力大 | 写入节流，阈值 2000 个 token（Q-04） |
| 两个写入方同时写目标 | 后写的覆盖先写的 | 续推与工具调用不会同时发生；用量核算写入前重新读取目标，以读到的状态为准；写入后重读确认 |
| session-management 用 waterfall 发布 `pre/context` 的修改尚未完成时，goal 的工具隐藏不生效 | 已经改成 waterfall 发布（见 第 8 章 8.2.4 节）。但 goal 当前的监听器只改写载荷、不设置决策的覆盖项，工具隐藏仍然不生效（见 第 8 章 8.2.3 节），待修复 |
| goal 目录下的测试能否被发现 | 测试不运行，或者布局脚本报错 | 实现时验证；不行就把测试移到 execution-plans 的 `tests/` 下（见 第 10 章 10.3 节） |

### 11.7 实施顺序

每一步完成后，契约仓和 Core 仓都能独立编译。

| 步骤 | 仓库 | 内容 |
|---|---|---|
| 1 | 契约仓 | 新增 `InputOrigin`；`LoopInput` 加来源与限额字段；`RunAgentRequest` 加限额字段；目标类型加 `revision`。全部带默认值 |
| 2 | Core 仓 | 更新契约依赖；补齐 `LoopInput` 与 `RunAgentRequest` 的构造点；`cargo check` 通过 |
| 3 | 契约仓 | 新增续推询问的事件与两个类型；`LoopLifecycleHook` 加用量字段；`AgentCompleted` 加两个字段；新增目标更新事件 `session.goal.updated` 的类型 |
| 4 | Core 仓 | Runtime：`RunStage::Continuing`、结算三段结构、发布续推询问、按来源写入输入、按 Run 的限额、Turn 级用量、轮间通知。补 Runtime 的测试 |
| 5 | Core 仓 | goal 的骨架：execution-plans 的 crate 与入口、goal 的业务服务、状态迁移、元数据读写；假服务；状态迁移的测试 |
| 6 | Core 仓 | 续推监听、用量核算、评估器、暂停验证器、证据、提示词；续推决定的测试 |
| 7 | Core 仓 | 两个工具与可见性监听；工具的测试 |
| 8 | Core 仓 | `/goal` 命令、HTTP 路由、目标更新事件、插件清单登记、宿主挂载 |
| 9 | 设计仓 | 回写规格：按 第 1 章 1.7 节，处理三处与规格不一致的地方（S-01、S-05、S-06），并回写三处补充（S-02、S-03、S-04）；补充 `revision` 字段的说明 |

第 1 步和第 3 步可以合并为契约仓的一次提交。分开列是因为第 1 步只加带默认值的字段，风险最低。

session-management 用 waterfall 发布 `pre/context` 这一处修改已经完成（Core 的提交 `3107dafa`），不再是本工作的前置条件（见 第 8 章 8.2.4 节）。

### 11.8 留给实现阶段决定

- goal 内模块的拆分粒度。
- 评估器与暂停验证器提示词的具体措辞，对齐参考实现即可。
- 续推消息里运行规则的具体措辞。
- 日志字段名。
- 测试文件的具体组织。

### 11.9 待确认事项汇总

20 项都已确认。下表是每一项的结论，详细说明在各自的章节。

| 编号 | 问题 | 章节 | 结论 |
|---|---|---|---|
| Q-01 | goal 的插件归属和代码位置 | 第 10 章 | 插件标识是 `execution_plans`；代码在 goal 目录，作为该 crate 的一部分 |
| Q-02 | 是否读取 TS 客户端写入的旧目标数据 | 第 5 章 | 不读取。这是全新的产品 |
| Q-03 | 无人值守下的工具名单与返回值 | 第 6 章 | 延后到接入 `-p` 时一起做，包括返回 `error_max_turns` |
| Q-04 | 用量写入元数据的阈值 | 第 6 章 | 2000 个 token |
| Q-05 | "同一根因阻塞重复 N 次即暂停"的 N | 第 4 章 | 5 |
| Q-06 | 评估器与暂停验证器的超时和调用方式 | 第 7 章 | 60 秒；调用方式参考 auto 权限分类器 |
| Q-07 | 待替换记录是否设失效时间 | 第 5 章 | 不设 |
| Q-08 | 是否新增目标变化的通知事件 | 第 9 章 | 新增 `session.goal.updated` |
| Q-09 | 没有会话标识时 `/goal` 的行为 | 第 9 章 | 提示目标只在持久化会话里可用 |
| Q-10 | 失败或停止的 Run 是否让目标暂停 | 第 4 章 | 转为 `paused`，与规格一致 |
| Q-11 | 预算在最后一个 Turn 触顶时模型收不到通知 | 第 6 章 | 接受 |
| Q-12 | 询问期间中断时不发布 `agent.aborted` 事件 | 第 3 章 | 不发布 |
| Q-13 | 询问期间中断后目标的状态 | 第 4 章 | 转为 `paused` |
| Q-14 | 是否使用对外的 `continuation_prompt` 字段 | 第 5 章 | 不使用 |
| Q-15 | 已用时长是否扣除暂停时间 | 第 6 章 | 扣除 |
| Q-16 | "空转"是否另外检查文件变更 | 第 7 章 | 不检查 |
| Q-17 | 模型能否创建目标 | 第 8 章 | 不能。模型没有 `create_goal` |
| Q-18 | `pre/context` 的分发方式 | 第 8 章 | 按 waterfall 设计，goal 用 `mapper` 监听器 |
| Q-19 | 会话运行时是否拒绝替换目标 | 第 9 章 | 不拒绝 |
| Q-20 | 无人值守的已消耗轮数是否持久化 | 第 10 章 | 本轮不持久化 |

## 附录

### A. 术语对照

| 术语 | 含义 | 出处 |
|---|---|---|
| goal 轮 | 一次用户输入或一次续推的完整执行，对应 Runtime 的一次 Run | 规格 F-GL-03 |
| Turn | 一次模型请求，加上这次响应里的全部工具调用 | 规格 F-GL-03 |
| 续推 | 一轮结束后，以一条系统输入开启下一轮 | 规格 F-GL-04 |
| 结算 | Runtime 把一次 Run 的终态写给提交者，并决定下一次 Run | 第 3 章 |
| 占位 | 结算中"终态已写入、尚未决定下一次 Run"的区间 | 第 3 章 |
| 评估器 | 判断目标是否达成的模型调用 | 规格 F-GL-05 |
| 暂停验证器 | 判断模型的暂停请求是否合理的模型调用 | 规格 UC-GL-04 |

### B. 相关设计

| 设计 | 文件 |
|---|---|
| 目标闭环需求规格 | 设计仓 `内置循环编排/…-goal.md` |
| Agent Loop 设计 | [agent-loop-design.md](agent-loop-design.md) |
| Agent Runtime 设计 | [agent-runtime-design.md](agent-runtime-design.md) |
| Agent 协同插件实现设计 | [2026-12-07-agent-coordination-plugin-design.md](../superpowers/specs/2026-12-07-agent-coordination-plugin-design.md) |

### C. 已放弃的早期方案

设计过程中考虑过、后来放弃的做法，留在这里说明原因。

| 早期方案 | 现在的做法 | 原因 |
|---|---|---|
| 新增一个 Loop 扩展注册表服务和一个受限通知类型，让插件向 Loop 注册扩展 | 不新增。Turn 级用量加在已有的生命周期事件上（E5），轮间通知用已有的共享数据字段（E6） | 注册表需要额外的注册与清理逻辑；已有的事件和字段足以承载这两项需求 |
| 为"是否存在续推监听器"给 Cordis 增加专门的查询接口 | 用 Cordis 已有的监听器清单查询判断 | 不需要改动 Cordis |
| HTTP 的状态冲突一律返回 409 | 使用 HTTP 辅助库里已定义的 goal 错误类别；"没有目标"返回 404 | 辅助库对每个错误类别规定了允许的状态码 |
