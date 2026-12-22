# Runtime V2 会话队列与互斥

Session State 按会话维护一条 FIFO，记录任务、领取代次、状态和可见事件。它不启动模型或执行压缩。启动时先加载恢复阻挡，再挂载 State、Compact、Runtime 和 Controller；退出时执行方先排空，State 最后退役。

## 输入和状态

- 空闲且没有前驱或命令阻挡时，Runtime 为本次 Prompt 安装 ActiveRun 后返回 `Started` 和真实 Run ID。HTTP 回执包含 `prompt_id` 和 `message_id`，不带 `commandUuid`。需要等待的输入返回 `Queued`，HTTP 通过 `commandUuid` 关联队列事件。每次提交冻结自己的身份、选项和限制。调用方使用 submission ID 等待终态，不把排位当作 Run ID。
- `prompt_async` 的普通输入（省略 `input_type` 或指定 `"prompt"`）统一先入队。`queued` 传 `true`、`false` 或省略都不指定执行时机。响应的 `queued` 表示已受理且没有立即启动独立 Run，不表示必须等当前 Run 结束。显式 `input_type: "command"` 保留原映射；内部调用仍可用 `steer=false` 指定 NextRun。
- Runtime 在会话串行区内申请 `StartPrompt`，只在成功后安装 ActiveRun。State 保存首项的主体和配置兼容键，直到回到 Idle。运行中，Runtime 只在仍接收输入时申请插队，State 只放行同主体、同配置的连续 Steer 前缀。NextRun、不同主体、不同配置或命令都是边界。无法无损表示的非文本输入明确拒绝。
- 首项在用户消息接管后确认。TurnStart 只取一次本轮输入。附件收集器按原有规则逐条判断可见性、重复和预算，不登记或校验插队批次。Runtime 在写入后核对实际消息的类型、标识、正文、静默位和顺序，只确认连续写入的前缀。未写入的后缀排在新到输入之前。无下一轮时，有令牌的输入原位退回，直投的内部通知首次入队。
- 队列按 FIFO 领取，但附件过滤不保证写入顺序。例如 P2 超出预算而 P3 能写入时，Runtime 发现写入有缺口会返回 `InstanceFaulted`，不会将这批输入确认为已消费。
- State 不把内部通知投影给客户端。可见条目变化发布 `agent-runtime/queue.snapshot`，曾进入等待区的 Prompt 在确认接管后发布 `agent-runtime/queue.consumed`。这两种事件保留原有信封来源供 SDK 转换。立即启动的 Prompt 仍通过 FIFO 领取和确认，不占公开排位，也不产生队列事件。若未接管就退回等待区，State 此时才公开该项。命令首次就绪也发 consumed，用来唤醒客户端；这时命令仍是 Pending。
- `Idle` 只表示没有活动 Run，不能用来判断命令是否正在压缩。命令占用由 Running 记录表达。输入队列不在 Session State 设置容量上限；如需限流，由 Runtime 的接纳层按自身配置执行。

## 命令与执行插件

命令白名单和执行插件的绑定由受信入口负责。Controller 的 HTTP 入队接口目前只开放 `compact`，不接受客户端指定执行插件。State 不按业务名称筛选命令；它要求命令来自客户端，且命令名、执行插件和意图摘要均非空白。命令名与插件名可以不同。每个会话的所有命令共用一个互斥名额，领取时必须匹配登记的执行插件、主体、命令名和意图摘要。

## 手动压缩

1. 向 `POST /api/v2/session/{sessionID}/queue` 提交 `kind: "command"`、`name: "compact"` 和 `arguments`（原 summarize 请求体）。202 返回 `commandUuid` 和可见排位。每个会话最多一个未完成命令。
2. 收到就绪事件或从 `GET /api/v2/session/{sessionID}/queue` 看到匹配的 `readyCommand` 后，用相同主体、相同业务参数调用原 v1 或 v2 summarize。不要在 summarize 请求中传队列 ID。v1 返回 true 后后台继续执行；v2 等待并返回摘要。未登记、未到队首或重复领取不能执行。外部 auto 标志不提供绕过路径。
3. `DELETE /api/v2/session/{sessionID}/queue/{id}` 只撤销本人尚未领取的客户项。State 删除 Prompt 后通过 `WorkCancelWaterfall` 的 `SettleRemoved` 动作通知 Runtime 结算等待者；命令没有提交报告。查询和撤销的主体取自宿主鉴权信息，内部调度读取受信视图。
4. TUI 批量撤销插队消息使用 `POST /api/v2/session/{sessionID}/preempt_cancel`，请求体为非空的 `commandUuids` 数组。接口按输入顺序逐条返回结果：State 先处理 Pending 项；已领取项再由 State 发起 `WorkCancelWaterfall` 的 `CancelUnconfirmed` 动作，Runtime 监听并返回 `WorkCancelDecision`，State 根据返回值完成对外映射。已领取但仍停留在 Runtime 本地缓冲、尚未确认进入模型上下文的 Prompt 为 `removed: true`；真正已确认进入模型上下文的项为 `removed: false, reason: "consumed"`；不存在、重复或无权访问的标识为 `removed: false, reason: "not_found"`。
5. 已领取的命令用普通 Abort 请求取消。取消不等于释放；命令任务安全退出后才释放令牌。

## 撤销与查询边界

`session-state-contracts` 定义队列状态事实与唯一一组撤销事件 `WorkCancelWaterfall`，由 Session State 发起、Runtime 监听：`CancelUnconfirmed` 撤销 Runtime 本地尚未确认的资源，`SettleRemoved` 结算已被 State 删除的 Prompt 等待者。Controller 不解析或持有 Runtime 控制服务。状态查询使用已有契约：`session.status` 合并 Session State 的开放会话目录与 Runtime 的已发布实例目录，再从 `SessionStateApi::get_status` 读取忙闲状态。新建或恢复事件会先登记 State 分区，因此尚未提交 Prompt 的会话也返回 `{type: "idle"}`。关闭流程中的会话从目录中排除，恢复事件会重新开放。`x-codeagent-active-run` 仅在请求指定会话时调用 `AgentRuntimeApi::active_run`。

## 中断当前执行

V2 的非定向 HTTP Abort 由 Controller 绑定已认证主体，直接调用 `SessionStateApi::abort(sid)`。State 在会话锁内选定当前 Run 或 Running 命令并核验主体，只复制该次执行的取消令牌，锁外触发。HTTP 返回的是本次是否命中执行，不表示已退出。没有 Agent 实例也能取消命令；只有 Pending 项或没有执行时返回 `false`，不会撤销任何等待项。

- Run：State 在 `StartPrompt` 领取时保存 Runtime 提供的令牌和主体，插队、审批等待、输入确认和释放都不会替换它，回到 Idle 时才清除。取消后不再向旧 Run 交付新输入。Worker 监听令牌并按本次 RunId 执行中断，等待 Loop 交回报告再结算。
- Command：State 在每次命令领取时单独签发令牌。取消后占用持续到安全释放，不会把迟到的信号传给后继。
- 指定 `x-codeagent-expected-run` 时只调用 `abort_run(sid, expected)`，旧 RunId 不会中断当前 Run 或命令。内部实例处置和未接入 V2 队列的旧内核仍只通过 Runtime 中断 Run。

例如 P1、P2、Compact、P3 依次受理，若 P2 错过 P1 的最后一次收集，P2 先成为下一 Run。Compact 就绪后即使客户端断线，P3 也不能越过它；只有命令执行完毕或授权撤销后 P3 才能启动。

实际压缩使用服务端生成的操作标识、截止时间和本次领取的取消信号。内部自动压缩属于已有 Run，不再等待手动队列。

## Session State 专项验证

- 单元测试：`cargo test --locked -p codeagent-plugin-session-state --lib`。直接验证状态迁移、插队与命令互斥、令牌失效、批量确认的原子性、Abort、关闭和重开。
- 事件顺序：`cargo test --locked -p codeagent-plugin-session-state --lib tests::events::`。通过通道暂停消费通知，在投递期间撤销后继输入，检查消费事件、原快照和撤销后快照的顺序。超时只用于检测卡死。
- 加上服务、插件和契约集成测试：`cargo test --locked -p codeagent-plugin-session-state`。并发撤销和领取同一首项只允许一方成功；撤销或释放后，队列仍可继续受理输入。

## 事件端到端验证

执行 `cargo test --locked -p core-bootstrap-runtime --test session_queue_e2e -- --nocapture --test-threads=1`。测试启动 Runtime V2 宿主和本地回环模型，通过 HTTP 提交请求，从工作区 `/api/v2/event` 读取 SSE。模型请求由测试逐次放行，不依赖固定延时。固定模型路径与动态目录一样，在推理服务发布后挂载压缩引擎。队列信封时间必须是 UTC 毫秒格式（如 `2026-12-19T00:00:00.123Z`），否则 EventJournal 会拒绝写入。

- 将 HTTP 回执的 `commandUuid` 与 `session.queued_command_snapshot`、`session.queued_command_consumed` 逐项比对。重复查询就绪命令不会重复通知，已撤销的 Prompt 不得被消费。
- 用 `prompt::idle_prompts_start_without_queue_events` 验证首次提交和回到 Idle 后的再次提交。两次 HTTP 都返回 `started`，公开队列为空，SSE 中没有排队快照或消费通知。
- v2 手动压缩：P1 直接启动，P2 和命令依次发出消费通知；同一 `messageID` 的 `session.next.compaction.started → delta → ended` 中，正文与 HTTP 摘要一致。收到 `session.compacted` 后才能消费 P3。
- v1 后台压缩：回执为 `true` 后仍持有命令。Abort 命中后，先收到无摘要的 `ended`，再消费后继 Prompt，不发布成功的 `session.compacted`。只有 Pending 命令时 Abort 返回 `false`。

单独运行 Prompt 场景：`cargo test --locked -p core-bootstrap-runtime --test session_queue_e2e -- prompt:: --nocapture --test-threads=1`。

- 首轮模型请求到达后，依次提交 TUI 形式的 `1+1`（`queued: true`）、省略 `queued` 和显式 `false` 的普通输入，借助只读工具触发下一 Turn。核对同一 Run 的模型请求按顺序各包含一次，并合并确认消费。显式命令输入指定的 NextRun 仍阻挡后到的插队输入。
- 附件过滤可单独运行 `cargo test --locked -p codeagent-plugin-session-management --test codeagent_context_attachments`，验证过滤空附件不阻挡后续有效项，收集器无需预先登记批次。
- 使用 `x-codeagent-run-session` 查询状态，把响应头 `x-codeagent-active-run` 作为定向中断的 `x-codeagent-expected-run`。中断应产生 `session.error`（`result=aborted`），排队输入仍启动。旧 RunId 返回 409，不影响新 Run；Idle 时不再返回活动 Run 头。
- 不指定 RunId 中断时，已领取但尚未写入的插队输入在原位恢复。它先于后到的不同配置输入启动，消费时沿用原来的 `commandUuid`。
- 审批场景使用临时工作区的 Write 请求。客户端按 `permission.asked` 的 ID 拒绝，核对 `permission.replied`、文件未创建和同一 Run 的 `busy → requires_action → busy → idle` 迁移。

## 关闭与恢复

Runtime 停止领取后通过受信 `list` 和 `remove` 处理尚未领取的输入，按实际撤销结果结算。State 暴露状态查询、入队领取、消费释放、撤销和 Abort 等能力，并在撤销已领取项时通过 `WorkCancelWaterfall` 与 Runtime 协作。关闭会话与普通 Abort 不同：关闭后不允许重新启动工作。

交互宿主在 SQLite 恢复日志中将队列归属与输入受理写入同一事务。命令登记时保存序号、ID 和意图摘要，启动前绑定操作号，安全结束后清除。若进程退出时仍有未决命令或无法证明是否写入的队列输入，该会话禁止自动认领与补写；恢复状态中的 `unresolved_session_commands` 和 `unverified_queue_sessions` 分别统计两类风险。其他会话可以继续恢复。没有恢复日志的部署仅保证进程内顺序与去重，不保证崩溃后自动续排。
