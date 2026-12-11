# 独立审批插件

PermissionApprovalPlugin 提供 codeagent.approval.ask 服务，负责请求、回复与结果观察，可单独挂载。权限插件只返回三态；外部调用方可另行向本服务创建请求。工具侧接入不属于本批实现。

新审批使用内存后端，重启后旧请求失效。存储替换点是 ApprovalStoreFactory / ApprovalStore。现有 codeagent.approvals.runtime 和 Turn 持久恢复链保持原行为。

TODO(权限审批衔接)：Ask 的独立服务可用；真实工具/权限事件如何映射到创建请求、请求范围、关联键、参数摘要及 Always 计划尚未接入，见[权限待接入清单](permission-framework.md#上游权限事件待接入)。

## 公共方法与身份

| ManagePermissionApproval 方法 | 作用 |
|---|---|
| create_permission_ask | 创建请求或返回保留窗口内的同一语义请求 |
| get_permission_ask | 查询当前状态与长期效果 |
| get_pending_permission_asks | 分页查询指定 scope 的待办 |
| count_pending_permission_asks | 只传 session ID，统计该会话全部 scope 下仍等待用户决定的 ask 数量，不受分页限制 |
| reply_permission_approval | 提交 Once / Always / Reject |
| wait_permission_approval | 等待决定与任何长期效果实际完成 |
| cancel_permission_ask | 取消一个 Pending 请求 |
| cancel_scope_permission_asks | 取消同一 scope 内的 Pending 请求 |

通过 Cordis 的 PermissionApprovalService 调用这些方法。插件不做身份认证和访问控制，谁能调用这些方法由 SDK 或 server 统一处理。每个请求带有自己的范围（subject、workspace、session），用于确定它属于哪个会话。

其他插件查询会话的待审批数量时，通过共享契约 `permission-contracts` 的 `PendingPermissionAsksService`（服务名 `codeagent.approval.pending_asks`）调用，不依赖审批插件的实现：

```rust,ignore
use permission_contracts::{CountPendingPermissionAsks, PendingPermissionAsksService};

let count = context
    .get::<PendingPermissionAsksService>()?
    .call_async(|service, _| async move {
        service.count_pending_permission_asks(session_id).await
    })
    .await??;
```

Agent Runtime 在收到 `permission.replied` 后按调用时刻从根目录查找这个服务：审批插件可能晚于 Runtime 挂载，不能用挂载时固定的依赖绑定。计数归零表示该会话的等待结束，Runtime 才会把实例从 `pending` 切回运行。

计数是查询时的快照，汇总 session ID 完全相同的所有主体和工作区；未指定 session 的请求不计入。查询会先处理到期状态，仅统计 `AskState::Pending`，不包含已批准但仍在处理 Always 授权效果的请求。没有待办或会话未知时返回 `0`，空 session ID 返回 `ApprovalError::InvalidRequest`；服务或存储不可用时返回错误。调用权限与其他审批方法一样由宿主控制。

## 创建、回复与状态

CreateAskRequest 包含 scope、幂等键、操作关联、展示内容、可选 timeout 和服务器生成的 Always 计划。审批保存关联摘要与展示信息；工具自己保存原始执行函数和输入。

同 scope、同 key、相同完整请求返回同一 ID；相同 key 改变语义则冲突。已有请求重试先查原记录，再判断是否需要创建，因而不依赖当前 handler、剩余容量或随机源重新生成请求。

请求从 Pending 进入 Approved / Rejected / Cancelled / Expired 后不反转。未配置超时时间时永不超时；插件配置里的 `ApprovalLimits.default_timeout` 优先，没有设置时读取配置项 `permissionWaitTimeoutMs`（单位毫秒，0 或未配置表示永不超时）；截止边界为 now >= deadline。运行比较使用单调时间，展示使用墙钟。

Reply 包含 request_id、command_id、choice 和反馈。Reply 与 Cancel 共享命令键空间：相同命令同内容重放，改内容或把 Reply 换成 Cancel 则冲突。回执保留原决定标识与 accepted_revision，并返回最新记录。并发回复、取消和过期只产生一次首次终态迁移。

## Once、Always 与实际效果

| 用户选择/效果 | 本次操作 | 长期效果 |
|---|---|---|
| Once | Approved | 不请求长期授权 |
| Reject | Rejected | 不调用授权处理器 |
| Always + Applied | Approved | 已确认生效，effective_reply=Always |
| Always + NotApplied | Approved | 已确认未生效，明确降级 Once |
| Always + OutcomeUnknown | Approved | 无法确认提交结果，effective_reply 为空 |

Always 的批准与长期效果分开记录。UI 可以先收到“决定已接受”；wait_permission_approval 会在效果仍 Pending 时继续等待。服务返回实际审批与效果结果；如何继续原业务由调用方处理。

未提供有效计划时，不展示 Always；用户仍可批准一次或拒绝。已提供的计划在回复时遇到 handler 缺失或格式不兼容，可明确记录未应用并降级 Once。

Unknown 不伪称授权成功或干净降级，也不会自动无限重试。它表示本地处理已结束但外部提交结果无法确定；本次操作仍有用户明确批准。

## 扩展长期授权行为

ApprovalEffectHandler 提供 descriptor、validate、apply。计划固定 handler_id、plan_schema、parameters 和用户可见范围。兼容的当前处理器可执行原计划；不支持的格式不会重新解释旧参数。validate 只校验，不执行授权。

提供方通过 provide_effect(&run, handler) 声明业务贡献；注册资源和调用有效性由 Cordis 管理。审批核心不写规则或切模式。

本轮提供两个桥接：

| 桥接 | 效果与冲突 |
|---|---|
| SettingsRuleGrantEffect | 调用权限插件的 EditPermissionRulesService.add_permission_rule；配置文件和内存里的规则在同一次调用里更新，同一条规则不会重复写入 |
| SessionModeGrantEffect | 调用 SessionPermissionModeService.set_session_permission_mode（带版本检查的 ModeSelection）；会话版本变化时不覆盖用户的新选择 |

调用方提供固定的长期授权计划。组合根在相应业务服务可用时装配桥接。长期授权实际写入不等于所有未来调用都会自动放行；后续裁决仍遵循模式和其他策略，见[权限结果合并规则](permission-framework.md#权限判断怎么走)。

## 等待、取消、容量与通知

存储的 observe 原子读取并订阅最新版本。多个等待者相互独立，丢弃一个等待 future 不改变请求。Reply 先于 wait 到达时也能直接取得已记录结果。

ApprovalLimits 配置 Pending、每 scope、总记录、等待者、分页、展示大小、未完成效果、效果并发、截止和保留时长等边界。超限明确失败，不取消其他请求。终态且效果完成后进入保留窗口，之后可回收；已有观察者保留已完成结果。

Pending 时取消可以阻止授权任务创建。Always 已接受后，取消工具等待不会撤销用户已经要求的长期授权。效果处理期限包含排队时间；未开始且过期的任务不执行，已运行的处理须报告实际结果。

决定和效果记录原子提交。接纳后的异步效果使用 Cordis 受管事件回调，与 Reply 客户端是否继续等待无关；定时检查只唤醒仍未开始的业务记录。业务不维护私有工作任务管理器。

业务关闭回调取消 Pending、唤醒观察者并结束尚未开始的效果；已开始效果以实际结束结果归档。服务撤回、在途回调和资源清理的编排属于 Cordis。

审批插件发布带统一外层的进程内事件 `permission-approval/request.asked`、`request.timed_out`、`request.resolved` 和 `request.effect_resolved`，对外转换成 permission.asked、permission.replied、permission.timeout（见 `docs/permission-framework.md` 的“通知事件”）；原有的 approval.* 内部事件已删除。事件通知尽力投递，失败不回滚存储；查询和本地 wait 仍以记录为准。

## 验证与后续范围

审批状态、竞争、限额、等待与幂等由 tests/permission_approval_requests.rs 验证；效果、计划兼容、授权回执与真实业务桥接由 tests/permission_approval_effects.rs 验证；独立挂载及关闭行为由 tests/plugin.rs 验证。本批不包含工具侧接入及工具联合测试。

当前后端不提供跨重启审批恢复。后续持久化须同时支持决定与效果原子提交、幂等、观察及恢复语义。公开 HTTP/SSE、交互页面和旧持久链路迁移另行实施。
