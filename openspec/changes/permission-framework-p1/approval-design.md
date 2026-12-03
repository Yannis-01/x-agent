# 独立审批插件详细设计

## Context

本文件是联合 change 中审批机制的单一设计入口；PermissionEvaluatePlugin 的模式/规则机制仍在 design.md。本批已获用户授权并实现，当前交付仅含权限与 Ask 范围，工具接入另行实施。

已确认：PermissionApprovalPlugin 是独立 Cordis 插件；工具收到权限 Ask 后调用它。新插件采用纯内存，进程重启后旧请求失效；存储接口可替换。现有 RuntimeApprovalService、检查点和持久恢复链保留，不作为新插件的默认后端。

已确认 Reply 包含“批准一次 / 始终允许 / 拒绝”。始终允许通过业务扩展实现规则或模式变更，通用审批核心不直接写规则。下述状态与效果处理是本次联合设计的实施基线。

## A1. 组件、设计模式和依赖

```mermaid
classDiagram
    class PermissionApprovalPlugin
    class PermissionApprovalService {
        create_permission_ask()
        get_permission_ask()
        get_pending_permission_asks()
        reply_permission_approval()
        wait_permission_approval()
        cancel_permission_ask()
        cancel_scope_permission_asks()
    }
    class PermissionApproval
    class ApprovalStateMachine {
        decide_transition(record, command, now)
    }
    class ApprovalStore {
        <<interface>>
        lookup_creation()
        create_if_absent()
        transition()
        observe()
        claim_effect()
        complete_effect()
        collect()
    }
    class MemoryApprovalStore
    class GetPermissionApprovalHandler {
        get_permission_approval_handlers()
        get_permission_approval_handler(handler_id)
    }
    class ApprovalEffectHandler {
        <<interface>>
        validate(plan)
        apply(effect_id, plan, signal)
    }
    class Cordis
    PermissionApprovalPlugin --> PermissionApproval
    PermissionApprovalService --> PermissionApproval
    PermissionApproval --> ApprovalStateMachine
    PermissionApproval --> ApprovalStore
    ApprovalStore <|.. MemoryApprovalStore
    PermissionApproval --> GetPermissionApprovalHandler
    GetPermissionApprovalHandler --> ApprovalEffectHandler
    Cordis ..> PermissionApprovalPlugin : 生命周期与服务
    Cordis ..> PermissionApproval : 定时与受管异步执行
```

| 机制 | 具体落点 | 边界 |
|---|---|---|
| 状态机 | ApprovalStateMachine | 决定请求迁移，不执行工具、不判断权限模式 |
| Repository/依赖倒置 | ApprovalStore | 审批记录、命令回执与效果记录的业务原子性 |
| 观察机制 | Store.observe + revision | 查询与订阅原子配合，不依赖 SSE 唤醒 |
| 策略注入 | Clock、AskIdSource、EventSink | 控制业务时间、ID 与通知，不管理运行时 |
| 应用服务 | PermissionApproval | 创建、回复、等待、到期和关闭时的业务处理 |
| 策略与目录视图 | GetPermissionApprovalHandler + ApprovalEffectHandler | 按业务 ID 查询处理器，Always 业务可扩展 |
| Cordis 适配 | PermissionApprovalPlugin + PermissionApprovalService | 按基座规范声明服务、处理函数与业务回调 |

插件装卸、扩展注册撤销、服务引用有效性、在途调用、异步任务与资源清理均归 Cordis。PermissionApprovalPlugin 不实现注册所有权协议、服务实例标识或任务管理器。Store 替换仍须满足相同业务原子性与观察语义。

## A2. 插件与服务接口

拟定服务名为 `codeagent.approval.ask`，与现有 `codeagent.approvals.runtime` 区分。该命名是业务 Service 提案，不修改 Cordis 通用 API。

```rust
type ApprovalFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, ApprovalError>> + Send + 'a>>;

trait ManagePermissionApproval: Send + Sync {
    fn create_permission_ask(&self, access: ApprovalAccess, request: CreateAskRequest)
        -> ApprovalFuture<'_, CreateAskReceipt>;
    fn get_permission_ask(&self, access: ApprovalAccess, id: AskRequestId)
        -> ApprovalFuture<'_, AskRequestView>;
    fn get_pending_permission_asks(&self, access: ApprovalAccess, query: PendingAskQuery)
        -> ApprovalFuture<'_, PendingAskPage>;
    fn reply_permission_approval(&self, access: ApprovalAccess, command: ReplyAsk)
        -> ApprovalFuture<'_, ReplyReceipt>;
    fn wait_permission_approval(&self, access: ApprovalAccess, id: AskRequestId)
        -> ApprovalFuture<'_, AskResolution>;
    fn cancel_permission_ask(&self, access: ApprovalAccess, command: CancelAsk)
        -> ApprovalFuture<'_, CancelReceipt>;
    fn cancel_scope_permission_asks(&self, access: ApprovalAccess, scope: AskScope)
        -> ApprovalFuture<'_, CancelScopeReceipt>;
}
```

PermissionApprovalService 是 core-services 对该领域端口的薄包装；调用方通过 Cordis 服务接口调用；引用有效性和在途调用遵循基座契约。业务关闭处理作为 Cordis 生命周期回调，不另建公共运行时控制接口。

ApprovalAccess 来自可信宿主/接入层调用上下文；scope 至少绑定 subject、可选 workspace 与 session。申请方管理自身请求，回复入口需要相应 scope 的 Reply 权限；请求表单不能自行声明更高权限。具体认证仍由既有入口负责，本文件不新建账号体系。

ReplyAsk 包含 request_id、command_id、choice（Once / Always / Reject）、可选反馈 message；不能由 Reply 替换创建时绑定的 scope、关联摘要或长期授权参数。Reply 与单请求 Cancel 共用 (request_id、command_id) 命令去重空间，命令指纹包含操作种类；用同一个 command_id 把 Reply 改成 Cancel 同样是 IdempotencyConflict。所有请求 API 对不匹配身份/scope 统一返回 NotFound，不向其他 scope 暴露请求内容。

## A3. 请求、关联与返回数据

```rust
struct CreateAskRequest {
    scope: AskScope,
    idempotency_key: IdempotencyKey,
    correlation: AskCorrelation,
    presentation: AskPresentation,
    timeout: Option<Duration>,
    always_plan: Option<AlwaysAuthorizationPlan>,
}

struct AskCorrelation {
    category: String,       // 例如 tool_execution；通用服务不分支执行
    operation_id: String,   // 工具场景为 tool_use_id
    binding_digest: [u8; 32],
}

struct AskPresentation {
    title: String,
    message: String,
    details: serde_json::Value,
}
```

原始工具参数由工具执行编排冻结保存。审批仅接收用于确认的展示数据和绑定摘要，不拥有工具执行闭包。相同批准不得改用于其他 session、operation_id 或参数摘要。

AskRequestId 是不可预测的随机业务 ID，由注入的 AskIdSource 生成；本次使用系统随机源，失败返回 RandomnessUnavailable，不回退为可重复的局部计数器。新内存 Store 初始为空；重启后查询旧请求返回 NotFound。业务 ID 不承载插件实例或服务发布身份。

AlwaysAuthorizationPlan 是申请方在创建时绑定的服务器侧业务计划，包含 handler_id、plan_schema（业务计划格式）、冻结参数及用户可见的授权范围摘要。通用核心不解释 parameters 中的规则/模式字段。只有计划存在、handler 可用且 validate 成功时，记录的 allowed_replies 才包含 Always；否则仍可创建本次审批，但只能选择 Once / Reject。Reply 不能自行构造一个新的 Always 计划。

AskRequestView 包含 id、scope、correlation、presentation、state、revision、created_at、deadline_at、terminal_at 及保留截止信息。列表展示不返回原始敏感工具输入。CreateAskReceipt 包含当前记录与 created/replayed 标志；Reply/Cancel 回执包含不可变的决定标识/accepted_revision、最新 request_view 和本次 applied/replayed 信息，不仅返回 bool。重放保留原决定标识，但最新 view 可以从 effect Pending 更新为 Applied；不能反复返回一份永远停在 Pending 的旧快照，也不承诺整个回执字节不变。重放操作本身 applied=false、replayed=true，不重复发状态/效果事件。

Create 的幂等键作用域为 (申请方 scope、idempotency_key)，限当前 Store 的保留窗口。同一 scope 内相同键和相同完整语义请求在记录保留窗口内返回同一 ID，包含已终态记录；同一 scope 内同键不同关联/展示/timeout/always_plan 语义返回 IdempotencyConflict，不再创建。不同合法 scope 使用相同字符串键相互隔离。timeout 为空表示使用插件默认值；比较使用请求 timeout 选项本身，不能重试时按当前时钟算出新 deadline 并误报冲突。

Create 顺序固定为：身份/结构与大小校验 → 按 scope/key/原始语义指纹探测已有记录 → 命中则返回现有记录 → 仅缺失时验证新 Always 计划、生成新 ID、检查新记录容量并 create_if_absent 原子竞争。并发缺失者即使都完成了纯 validate，最终也只能创建一条记录。命中旧记录时仍经标准到期检查返回实际当前状态，但不延长原 deadline。已存在请求的等价重试不能因 handler 已不可用、容量已满、时钟推进或随机源暂时不可用而错误地再校验/创建；同键不同语义仍冲突。

幂等保证窗口受内存终态保留策略限制；本插件不承诺跨重启或永久去重。工具自身的调用幂等与执行一次性不能依赖审批 ID 代替。

## A4. 原子存储与等待机制

MemoryApprovalStore 包含记录索引、scope 待办索引、创建幂等索引、回复命令索引和截止时间索引。全部状态写入经同一 Store 事务入口串行化；读锁仅用于获取快照，不跨 await。

```rust
trait ApprovalStore: Send + Sync {
    fn lookup_creation(&self, scope: AskScope, key: IdempotencyKey,
        fingerprint: RequestFingerprint) -> ApprovalFuture<'_, Option<AskRecord>>;
    fn create_if_absent(&self, command: StoreCreate)
        -> ApprovalFuture<'_, StoreCreateReceipt>;
    fn get(&self, id: AskRequestId) -> ApprovalFuture<'_, AskRecord>;
    fn get_pending_permission_asks(&self, query: PendingAskQuery)
        -> ApprovalFuture<'_, PendingAskPage>;
    fn transition(&self, command: StoreTransition)
        -> ApprovalFuture<'_, StoreTransitionReceipt>;
    fn observe(&self, id: AskRequestId)
        -> ApprovalFuture<'_, Box<dyn AskObservation>>;
    fn claim_effect(&self) -> ApprovalFuture<'_, Option<ClaimedEffect>>;
    fn complete_effect(&self, claim: ClaimedEffectKey, result: EffectApplyOutcome)
        -> ApprovalFuture<'_, StoreTransitionReceipt>;
    fn collect(&self) -> ApprovalFuture<'_, CollectionReceipt>;
}

trait AskObservation: Send {
    fn latest(&self) -> Arc<AskRecord>;
    fn changed(&mut self, observed: AskRevision)
        -> ApprovalFuture<'_, Arc<AskRecord>>;
}

trait ApprovalStoreFactory: Send + Sync {
    fn open(&self)
        -> ApprovalFuture<'_, Arc<dyn ApprovalStore>>;
}
```

StoreTransition 是内部 Once/Always/Reject/Cancel/Expire 及排队效果到期命令，包含命令幂等信息；Always 包含互斥的准备结果：已验证的可排队效果 job，或明确不可执行的降级原因；决定原子提交，不把基座服务/任务控制对象写入领域 Store。Store 在提交临界区内读取 Clock 并用纯 ApprovalStateMachine 决策、比较记录版本、更新索引/本地观察与 job，再返回 applied/replayed/事件事实回执。协调器不会在锁外读状态后直接覆盖记录。complete_effect 只接受该 job 的领取凭证及效果结果，不能修改请求的批准/拒绝状态。

Store.observe(id) 在同一个短临界区内完成“读取记录 + 建立状态观察句柄”。其公开领域返回是抽象 AskObservation，而不是把 Tokio watch 类型泄漏到 core-contracts。内存实现使用 watch 保存最新 Arc<AskRecord>；状态提交与 watcher 更新同一事务完成。

```text
wait_permission_approval(id):
  observation = store.observe(id)   // 原子读取与订阅
  loop:
    record = observation.latest()
    if record 是终态且 effect 不是 Pending: return 对应结果
    await observation.changed() 或插件/调用者取消
```

wait 可有多个观察者；观察者数量受配置限制。Reply 在 wait 之前到达时，observe 直接读到实际状态；Once/Reject 已结束则立即完成，Always 的效果仍 Pending 则继续等待效果结果。等待 future 被丢弃只注销该等待者，不自动否定其他等待者，也不改变请求；工具取消由明确 cancel/cancel_scope_permission_asks 命令完成。

通知与状态分离：Store 提交并更新本地观察者后，Coordinator 才投递外部事件；事件丢失或 UI 断线不影响 wait，UI 可通过 get/get_pending_permission_asks 重新获取当前事实。

## A5. 超时、容量与回收

默认等待时长沿用旧设计 120 秒，可配置。请求 timeout 必须为正且不超过配置的最大值，不能通过 0/溢出产生无限等待。运行中比较使用单调时钟，展示时间使用墙钟；测试注入 Clock，不以长时间 sleep 验证边界。

DeadlineProcessor 根据截止索引确定应到期的业务记录，由 Cordis 定时能力触发检查；定时资源由基座管理。公共 get/list/wait/新 Reply/Cancel 命令发现 Pending 已到期时，也先经同一状态迁移入口处理过期；准确命令重放仍返回既有决定。这样超时 Cancel 与查询不会与 Reply 使用不同边界。截止边界定义为 now >= deadline。

ApprovalConfig 必须提供正数上限：总 Pending、每 scope Pending、总记录、总等待者、单请求等待者、单页条数、展示数据字节数、总待处理效果、并发效果处理数、效果处理时长和终态保留时长。并发效果处理数不得超过待处理效果上限，由 Cordis 执行配置约束实际并发，时长加法必须检查溢出。命中上限返回 CapacityExceeded，不偷偷取消别人的请求，也不把未确认操作批准。资源分配在上限检查后使用可失败分配方式。

终态在保留窗口内供等待、查询和幂等重试；回收只处理请求已终态、effect 不是 Pending、无活动效果任务且超过窗口的记录，同时清理索引。保留窗口从决定与效果都结束时开始。活跃观察者保留自己的终态 Arc；回收不能让已建立等待变成永久挂起。查询已回收或新 Store 中不存在的 ID 返回 NotFound；调用方不得将 NotFound 当作批准。

## A6. Cordis 生命周期回调与业务通知

MemoryStoreFactory.open() 为本轮新审批提供空内存后端；StoreFactory 是业务存储替换点，不接收插件加载身份。重启后请求不恢复。

Cordis 触发业务关闭回调时，协调器把仍 Pending 的请求按同一状态机转为 Cancelled，更新本地观察者；已提交的终态请求不反转。尚未开始的效果记录为 NotApplied；已开始效果按基座报告的实际业务处理结果归档，见 A10。回调可以重复调用，不重复生成终态事件。

服务停止接纳、引用失效、在途调用处置、定时/异步任务停止和资源清理由 Cordis 编排。业务不实现“封闭代次、撤回注册、等待许可、join/abort”的运行时顺序。基座必须能触发上述业务回调并可靠承载已接受效果；缺失能力按主设计 D1-9 单列前置条件。

审批独立于权限。仅移除审批能力时，权限仍可返回三态；工具不能取得审批结果时停止本次 Ask 调用。

（已更新）对外事件改为 permission.asked、permission.replied、permission.timeout，各带微秒时间戳；下列旧事件名仅作历史记录。原设计：approval.asked、approval.resolved、approval.effect_resolved 携带 request_id、scope、revision 和最新业务状态，不携带插件 epoch 或原始工具输入。外部投影可按 request_id/revision 去重。事件尽力投递，失败不回滚业务提交；查询与本地观察提供当前事实。HTTP/SSE 协议与旧事件迁移另行设计。

## A7. 组合原则

TODO(权限审批衔接)：下述为目标组合边界，真实权限事件尚未接入；从事件提取申请身份、操作关联、参数摘要和 Always 计划的映射未实现。Ask 独立服务的状态与存储逻辑不依赖这项接入，不能把其测试通过表述为真实工具事件已联通。

工具模块只消费 ManagePermissionApproval / PermissionApprovalService，权限模块不引用审批类型。其他业务也可创建请求，通用审批按 category 保存关联而不执行任意业务回调。

批准本次调用只允许工具继续同一 frozen_call；不自动添加规则、切模式、修改白名单或恢复旧 Turn 检查点。现有持久化 RuntimeApprovalService 的回执不能当作此新服务的批准凭据，两者服务名、ID 与数据模型明确区分。

Reply 与始终允许的具体处理见 A8～A11。以下机制与本文件上文共同作为实现与验收依据。

## A8. 请求状态与 Reply 状态机

请求状态与长期授权效果状态分开保存，防止把“批准本次”与“长期授权已写入”混成一个 bool。

```rust
enum AskState { Pending, Approved, Rejected, Cancelled, Expired }
enum ReplyChoice { Once, Always, Reject }
enum AlwaysEffectState {
    NotRequested,
    Pending,
    Applied { business_receipt: EffectReceipt },
    NotApplied { reason: EffectFailure },
    OutcomeUnknown { reason: EffectFailure },
}
```

默认初始记录为 Pending、revision=0、effect=NotRequested。请求状态只允许 Pending 进入一个终态；终态请求状态不反转。Always 的效果处理可以在 Approved 状态下继续更新 effect 与 revision，不改变已经接受的本次批准。

```mermaid
stateDiagram-v2
    [*] --> Pending
    Pending --> Approved: Once / Always
    Pending --> Rejected: Reject
    Pending --> Cancelled: Cancel
    Pending --> Expired: Deadline
    Approved --> [*]
    Rejected --> [*]
    Cancelled --> [*]
    Expired --> [*]
```

Approved 的 Always 效果有单独的 Pending → Applied / NotApplied / OutcomeUnknown 过程；不会把请求状态改回 Pending。

| 当前状态 | 操作/条件 | 新请求状态 | 效果状态与结果 |
|---|---|---|---|
| Pending | Once，且未到截止时间 | Approved | NotRequested；本次获准 |
| Pending | Reject，且未到截止时间 | Rejected | 不调用效果 handler |
| Pending | Always，创建时允许且未到期，需排队执行 | Approved | Pending；原子记录唯一效果任务，随后执行 |
| Pending | Always 原本允许，但业务 handler 已不可用或不支持冻结计划格式 | Approved | NotApplied；直接 effective Once，不创建 job |
| Pending | Cancel，且未到截止时间 | Cancelled | 不调用效果 handler |
| Pending | 新命令/查询发现 now >= deadline | Expired | Reply/Cancel 均不再产生其他终态 |
| Approved/Rejected/Cancelled/Expired | 相同 command_id、相同 payload 重试 | 保持原状态 | 返回原决定标识和最新状态视图，不重复迁移/创建效果任务 |
| 存在已记录命令 | 同 command_id、不同 payload | 保持原状态 | IdempotencyConflict |
| 任一终态 | 新 command_id 尝试改变决定 | 保持原状态 | AlreadyFinalized，返回实际终态的错误信息 |
| Pending | 未提供的 Always 选项 | Pending | InvalidChoice，不降级伪装成用户选 Once |
| Approved + effect Pending | handler 确认业务效果已提交 | Approved | Applied，effective_reply=Always |
| Approved + effect Pending | handler 确认未提交、未开始时不可用或排队到期 | Approved | NotApplied，effective_reply=Once，was_downgraded=true |
| Approved + effect Pending | handler 无法确认是否已提交 | Approved | OutcomeUnknown，effective_reply 不声称 Always 或 Once，告知长期效果需查询 |

每次处理按“身份/结构校验 → 命令去重 → Pending 到期判断 → 终态保护 → 选项与业务命令校验 → 原子提交”排序。终态 × 新用户操作（Once、Always、Reject、Cancel）返回 AlreadyFinalized；准确命令重放保留原决定。内部 Expire 遇已终态是无操作，不生成第二条终态事件。命令去重先于版本冲突，确保正常重试不会因自己已提交的版本变化失败。

并发 Reply/Cancel/Expire 通过 Store.transition 在同一个临界区内判定并提交，首次成功的终态迁移获胜；在临界区内按 Clock 重新检查截止时间，now >= deadline 的 Pending 必须先转 Expired，Reply/Cancel 不再取得另一终态。两条不同 Reply 最多有一个 applied=true。到期的新 Reply/Cancel 返回 AlreadyFinalized(Expired)，get/wait 返回 Expired 记录；内部到期迁移和事件仅一次。结构、授权或未接受选项的校验错误不占用命令键，命令重放规则针对已记录的接受结果。

拒绝只影响该请求，不自动拒绝同 session 的其他请求。批量取消经明确 cancel_scope_permission_asks 调用：对匹配 scope 的 Pending 逐条使用同一到期/取消顺序，对已终态记录只计 skipped，不以新的 Cancel 命令反复冲撞终态；回执包含实际 cancelled/expired/skipped 数。重复批量关闭无额外迁移和事件。

## A9. 始终允许的业务扩展

```rust
struct AlwaysAuthorizationPlan {
    handler_id: EffectHandlerId,
    plan_schema: PlanSchema,
    parameters: JsonValue,
    authorization_summary: EffectPresentation,
}
trait ApprovalEffectHandler: Send + Sync {
    fn descriptor(&self) -> ApprovalEffectDescriptor;
    fn validate(&self, plan: &AlwaysAuthorizationPlan,
        request: &CreateAskRequest) -> Result<ValidatedEffectPlan>;
    fn apply<'a>(&'a self, effect_id: EffectId,
        plan: &'a ValidatedEffectPlan, signal: EffectSignal)
        -> ApprovalFuture<'a, EffectApplyOutcome>;
}
enum EffectApplyOutcome {
    Applied(EffectReceipt),
    NotApplied(EffectFailure),
    OutcomeUnknown(EffectFailure),
}
```

提供方按 Cordis 规范声明 ApprovalEffectHandler 扩展。GetPermissionApprovalHandler 仅提供 get_permission_approval_handlers/get_permission_approval_handler 的业务视图；扩展注册、替换、卸载和调用引用由 Cordis 管理。

创建时 validate 只检查计划与说明，不执行授权；经过验证的参数、授权范围摘要与 plan_schema 固定保存。Reply 不能上传新参数或扩大授权范围。后续按 handler_id 查询当前可用能力，并检查其是否支持冻结计划的业务格式；支持时可处理该计划，无需业务追踪插件实例。不可用或格式不兼容且尚未执行时记 NotApplied；创建时已提供 Always 的请求可明确降级 Once，创建时未提供的请求仍返回 InvalidChoice。不使用另一种格式重新解释旧参数。

两个业务适配器位于 ask_effects/，不放入 ask/ 通用协调器：

| 适配器 | 消费的业务端口 | 幂等与冲突语义 |
|---|---|---|
| RuleGrantEffect | RuleManagement.grant_permission_rules | effect_id 映射通用 command_key；规则更新和回执同事务；同内容重放，异内容冲突；稳定规则 ID，不覆盖 deny 或删改其他规则；旧效果重试不恢复用户后来删除的规则 |
| SessionModeGrantEffect | ManageSessionPermissionMode.compare_and_set_session_permission_mode | 检查计划内 expected_revision 与目标模式；同 effect_id 重放原回执，会话已被其他动作改变则 NotApplied，不覆盖新选择 |

组合根通过 Cordis 独立装配这些可选桥接。缺少对应业务服务时不提供该桥接计划；两个主插件不因此互相引入必需依赖。可信申请方决定本次提供哪种冻结业务计划，审批不内置 Bash/Write 等工具名分支。

新增授权方式只需实现 handler 并按 Cordis 规范声明扩展。审批状态机、Reply 和工具等待流程均不改。

## A10. Always 的提交、等待与失败处理

```mermaid
sequenceDiagram
    participant UI as 回复入口
    participant Coordinator as PermissionApproval
    participant Store as ApprovalStore
    participant Cordis as Cordis 受管执行
    participant Handler as 业务效果处理函数
    participant Tool as 工具等待方
    UI->>Coordinator: reply_permission_approval(Always, command_id)
    Coordinator->>Store: 原子记录 Approved + effect Pending + 唯一 effect_id
    Store-->>Coordinator: 决定已接受
    Coordinator-->>UI: ReplyReceipt
    Cordis->>Coordinator: 执行已接纳效果处理
    Coordinator->>Store: claim_effect
    Coordinator->>Handler: apply(effect_id, 冻结计划)
    Handler-->>Coordinator: Applied / NotApplied / OutcomeUnknown
    Coordinator->>Store: complete_effect
    Store-->>Tool: 观察到真实效果结果
```

效果记录/待处理索引属于业务 Store，与 Always 决定在同一事务提交；它不是业务自建的执行运行时。需执行的分支先检查业务容量，容量不足则不提交批准，返回 CapacityExceeded；已知无法执行而直接降级的分支不新增待处理效果。claim_effect 在 Store 内原子领取一个 effect_id，重复 Reply/多个观察者不创建第二条效果。

效果处理函数通过 Cordis 的受管异步能力执行；通知只是唤醒提示，待处理记录才是业务事实。基座负责接受后的执行归属、调用者断线、任务停止与资源清理；业务只提供领取、应用、结果归档和取消时的业务处理。此契约须先按主设计 D1-9 确认，不能以直接 Tokio spawn、私有工作任务管理器或业务 join/abort 来补齐。

Reply 返回决定回执；Always 可能仍为 effect Pending。wait_permission_approval 在效果 Pending 时继续等待，效果归档后返回本次批准及真实长期效果。客户端断线不撤销已接受决定；重试同命令返回原决定和最新视图。效果处理使用同一 effect_id，并通过业务回执防止重复应用；本内存服务不承诺跨进程 exactly-once。

处理期限从 Always 接受时起算，含尚未开始的时间。未领取效果到期时原子记 NotApplied；claim 与到期只有一方获胜，已过期记录不再执行。已开始的效果到期时由基座传递取消，业务处理函数协作结束并报告实际结果。尚有本地 I/O 时不发布虚假的“处理完成”。

业务结果区分 Applied、NotApplied、OutcomeUnknown。开始前确定无法执行可记 NotApplied；开始后连接中断等故障只有在业务回执能确认时才记 Applied/NotApplied，否则在基座确认本地操作结束后记 OutcomeUnknown。基座异常处置也需触发业务结果归档，避免记录永久 Pending。业务不判定运行时排空是否成功。

只有明确 NotApplied 才 effective Once、was_downgraded=true；OutcomeUnknown 不宣称长期授权成功或干净降级，也不自动无限重试。本次已有用户批准，工具仍活动且绑定一致时可执行本次。用户在接受 Always 后取消工具等待，不反转批准或回滚长期授权；Pending 时取消则可阻止效果创建。

## A11. 完整返回、错误与扩展边界

AskResolution 包含请求最终状态、关联绑定、requested_reply、effective_reply（可能为空）、effect_state 和 was_downgraded。只有 Approved 且效果不是 Pending 才形成可返回的本次批准结果；Rejected/Cancelled/Expired、未知 ID、绑定错误或服务失效均不能执行。

ApprovalError 至少包含 InvalidRequest、InvalidChoice、NotFound、IdempotencyConflict、AlreadyFinalized、CapacityExceeded、RandomnessUnavailable、Unavailable、StoreFailure；Always 的三种业务结果使用 EffectApplyOutcome，不把所有 Result::Err 都武断认定 NotApplied。

（已更新）事件改为 permission.asked、permission.replied、permission.timeout，不再发布 approval.* 事件。原设计：事件扩为 approval.asked、approval.resolved、approval.effect_resolved。决定事件与效果事件均携带最新 revision；收到决定事件不代表 Always 已应用。生产 HTTP/SSE 投影另行接入，但本次联合测试使用真实进程内事件，不仅 mock EventSink。

本次提供内存后端和可替换存储契约，不把新服务接管旧持久审批链称为简单存储替换。后续引入持久化需要同时实现原子决定+job、回执去重、观察、恢复和效果幂等，不能简单换一个 HashMap 类型就宣称完成持久恢复。

## A12. 审批验收与测试归属

主 design.md 的 Spec → Test 映射是唯一验收清单，审批场景覆盖 A2～A11。公开业务行为由真实 Cordis 服务测试验证；Clock、随机 ID、Store 故障和效果结果可控注入。

插件测试仅断言业务关闭回调后的 Pending 取消、观察结果和效果归档。服务实例有效性、任务清理顺序、插件替换/卸载等基座机制在 Cordis 自身验证，本业务不另建对应测试套件。新内存后端测试只断言旧请求不恢复。

本文件与主设计共同描述权限与 Ask 的交付范围，不包含工具侧实现或工具联合测试。
