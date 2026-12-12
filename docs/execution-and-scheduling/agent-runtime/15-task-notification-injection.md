# 15. 任务通知注入（`task.notification` → 插队队列）

> **实现状态**：已实现。实现位于 `crates/core/plugins/execution-and-scheduling/agent-runtime/src/v2/runtime/task_notification.rs`；事件类型由 `codeagent-plugin-task-jobs` 定义并从 crate 根 re-export，契约仓尚待补 `Event` 实现（见 §15.8）。

本章是 V2 增量：V1.3 的插队（Steering）只定义了“用户再发一条输入”这一种来源，本章补上第二种来源——**后台任务的终态通知**。队列、出队时机与注入路径全部复用 §8.2.1，不新增队列、不新增注入通道。

## 15.1 目标与非目标

**目标**：后台任务（子代理、命令等）在某一轮已经结束之后才进入终态时，发起它的会话仍然能看到结果；正在运行的会话在下一轮模型请求就能看到，空闲的会话被这条通知唤醒。

**非目标**：

- 不重跑任务、不重建恢复候选，也不改任务注册表的登记与结算；
- 不为通知创建 Agent 实例：通知里没有创建实例所需的模型与工具上下文，也没有调用方等待这条 Run 的回执；
- 不做同批合并与跨轮通知预算，一条通知对应一次受理（见 §15.8）；
- 不改 `task.notification` 的线上字段与事件名，也不改它到 SSE 的映射。

## 15.2 事件类型从哪来

Cordis 的事件按**类型身份**路由：注册监听时按 `TypeId` 记录，同一个事件名上出现第二个不同类型会被判定为事件类型冲突并拒绝注册。因此订阅方必须与发布方使用**同一个 Rust 类型**。`task.notification` 的 Cordis 事件由发布方 `codeagent-plugin-task-jobs` 定义，并通过 `jobs` 模块 re-export（`codeagent_plugin_task_jobs::plugin::jobs::{TaskNotification, TaskNotificationProperties}`）；Agent Runtime 直接引用同一份定义，不再另立一份同名字段的结构：

- `TaskNotificationProperties`：字段与 `core-wire::events::task` 的 `task.notification` 一致（`sessionID`、`task_id`、`agent_type`、`tool_use_id`、`status`、`output_file`、`summary`、`usage`、`foreground`、`cancelled`）；
- `TaskNotification`：`Event` 实现，`NAME = "task.notification"`。

这是插件之间唯一一处生产依赖，原因是 Cordis 没有按名订阅的入口，而契约仓目前只有 `core-wire` 的线上 DTO、没有该事件的 `Event` 实现。`check_plugin_boundaries.py` 里为此登记了一条收窄到具体路径的例外（`agent-runtime → codeagent-plugin-task-jobs` 的事件定义）；契约仓补上 `Event` 实现后，把依赖换成契约 crate、删掉例外即可。

## 15.3 时序

```mermaid
sequenceDiagram
    participant R as TaskJobsRegistry
    participant B as Bootstrap (emit_task_event)
    participant E as Cordis 事件总线
    participant T as Runtime (task_notification)
    participant I as AgentInstance
    participant C as ContextAttachments
    participant L as Loop
    R->>B: JobEvent::Notification（终态 + summary + 输出路径）
    B->>E: emit::<TaskNotification>（NAME = "task.notification"）
    E->>T: 全局监听器收到属性
    T->>T: 组装修队文本（§15.5）
    T->>I: accept_muted_input(Prompt, Steer)
    alt 实例运行中
        I->>I: 进入插队队列
        L->>C: 下一轮 TurnStart 的 context/attachments
        C->>I: 一次性出队
        C->>C: 写成会话里的用户侧附件消息
        L->>L: 从会话重新装配本轮请求，通知在第二轮可见
    else 实例空闲
        I->>I: 以新 Run 受理（等同 run_agent(steer = true)）
    end
```

装配方（bootstrap）把注册表事件投影成 Cordis 事件这一段已经在运行；本章只新增消费端。

## 15.4 投递规则

| 情形 | 行为 |
|---|---|
| 会话有在册实例，Run 进行中 | 进入插队队列，本 Run 下一轮上下文装配时注入 |
| 会话有在册实例，实例空闲 | 以新 Run 执行，用作唤醒；与 `run_agent(steer = true)` 同一语义 |
| 会话没有在册实例 | 丢弃，记 `debug`；不创建实例、不留下任何状态 |
| `foreground == Some(true)` | 丢弃：前台任务的终态已经作为工具结果同步返回，再注入是重复信息 |
| 插队队列已满、实例正在关闭或已故障 | 丢弃，记 `warn`（带错误）；不重试、不阻塞任务侧 |
| `task_id` 为空的通知 | 不会到达本监听器：装配方把它投影成 `task.subagent_idle` |

监听器注册在插件代次的上下文里（与权限等待监听同一处），随代次撤销释放。监听是全局的：同一进程存在多个插件代次时，只有拥有该会话实例的代次能在自己的实例目录里找到实例，因此一次通知只会投递一次。

## 15.5 注入文本

```
[task.notification] task task_web status=completed
agent_type: subagent
summary:
部署完成
output_file: C:/tmp/task_web.out
```

组装规则：

- 只带任务侧已经确定的事实，不追加第二份指示（读不读输出文件由模型自己决定）；
- `agent_type` 为 `None` 或空串时整行省略；`cancelled_by_user: true` 只在 `cancelled == Some(true)`（用户主动终止）时出现，系统清理不冒充用户终止；
- 摘要为空写 `(no summary)`；摘要超过 4 000 字符时只保留**尾部**并标注 `(truncated to the last 4000 characters)`——失败原因通常落在末尾，保留尾部比保留头部更有用；
- 输出文件路径为空时整行省略；
- 首行固定以 `[task.notification]` 开头，模型据此识别这是系统注入的任务终态，而不是用户的新指令。这条约定与中止说明 `[Request interrupted by user]` 一致：模型可见的注入文本自带来源标记。

### 15.5.1 `is_mute` 标注

通知不是用户说的话，而是 Runtime 自己产生的输入，因此受理时走 `accept_muted_input`。`is_mute` 随 `AcceptedInput` 受理，并在两条执行路径上分别落到 `Message.is_mute`：

- **插队路径**（Run 进行中、通知在下一轮 `TurnStart` 前被消费）：`SteerInput.is_mute` 交给序列化服务，消息按 `subtype: attachment` 的用户侧条目写入；
- **新 Run 路径**（实例空闲时唤醒，或“本轮最后一次 `TurnStart` 之后才到达、结算时转入排队队列”的通知）：`begin_run` 把 `AcceptedInput.is_mute` 存进 `ActiveRun`，worker 拼 `LoopInput` 时透传为 `is_mute: Option<bool>`（可选，`None` 与 `Some(false)` 都表示用户输入），`append_user_input` 按 `unwrap_or(false)` 设置 `Message.is_mute`。

两条路径的模型侧行为相同：下一轮请求照常看到这段文本。`Message.is_mute` 是会话契约里的既有字段，会话插件不需要为本特性做任何编码改动：会话服务按它决定是否广播事件。

`is_mute` 在会话服务里的既有语义是“不让上层感知”：这类消息不发布 `message/created` / `message/removed` 事件，但仍按 `is_persist` 落盘、仍在消息视图里可见。通知因此靠自己的 `task.notification` 事件被客户端读到，而不是靠消息事件；转录里不留旁路标注（`isMeta` 只服务 init 等既有条目），`codec::project` 从转录恢复时把 `is_mute` 固定为假——因此重启后只能靠 `[task.notification]` 首行标记识别，客户端要隐藏它只能按这个标记过滤。

用户插队输入（`accept_input`）的 `is_mute` 为假，行为与之前一致：消息照常发布事件，客户端按普通用户消息显示。

## 15.6 可观测性

| 日志 | 级别 | 属性 |
|---|---|---|
| `task_notification_steered` | debug | `session_id`、`task_id`、`status`、`submission_id`、`disposition` |
| `task_notification_without_instance` | debug | `session_id`、`task_id`、`status` |
| `task_notification_dropped` | warn | `session_id`、`task_id`、`status`、`error` |

摘要正文、组装后的文本与输出文件内容都不写日志：它们既可能包含提示词，也可能是大段内容。

## 15.7 测试

- 单元（`tests/unit/v2/runtime/task_notification.rs`）：文本只带任务事实、用户终止标记、空形态与空摘要的省略、超长摘要保尾；
- 单元（`tests/unit/v2/queue/steering/serializer.rs`）：用户插队不带 `is_mute`，Runtime 输入的 `Steer` 负载序列化成带 `is_mute` 的消息；
- 集成（`tests/runtime.rs`）：
  - `task_notification_is_steered_into_the_next_turn`：Run 进行中 emit 通知，第二轮请求以通知文本作为最新用户消息，且写入会话的消息 `is_mute` 为真；
  - `task_notification_without_an_instance_is_dropped`：没有实例的会话收不到通知，也不因此产生实例；
  - `task_notification_wakes_an_idle_session`：实例空闲时通知以新 Run 执行，唤醒后第二轮请求以通知文本开头，且写入会话的消息 `is_mute` 为真；
  - `foreground_task_notifications_are_not_steered`：前台任务的终态不再注入。

## 15.8 后续

1. 契约仓在 `task-jobs-contracts` 补上 `TaskNotification` 的 `Event` 实现后，本仓改用契约 crate 并删除 `check_plugin_boundaries.py` 里的那条例外；`task.started` / `task.progress` / `task.subagent_idle` 一并按单元归位。
2. 同批合并与跨轮通知预算（[background-jobs 设计](../background-jobs-design.md) 待办第 6 项）：当前一条通知一次受理，容量上限就是插队队列的 `max_pending_inputs`；需要合并时在投递前按会话聚合，而不是在本监听器里自建队列。
3. 通知与恢复候选是两件事：本章只投递终态事实，恢复接口仍走任务侧既有入口。
