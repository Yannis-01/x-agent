# 模型域事件设计

## Context

本设计记录 [AgentCore !411](https://gitcode.com/rit-cac/AgentCore/pull/411) 的模型事件设计。从一次请求看，两次 HTTP 尝试可以构成一次模型调用。一个 Agent Run 也可能在工具执行前后发起多次模型调用。客户端不能按错误条数或回复条数判断整轮结束。

### 横切约定

策略: 自主设计
参考源: 无

- 以 [进程内通知](specs/model-domain-events/spec.md) 和 [客户端交付](specs/model-event-delivery/spec.md) 为验收依据。文中的文件路径均相对仓库根目录。
- 事件是发生后的通知，通过 Cordis `emit` 发布。订阅者读取 `event.properties`，不返回改写值、不参与路由或重试决策。
- 业务载荷的 `model_request_id` 跨尝试复用。事件信封的 `uuid` 标识一次发布。SSE 外层 `id` 用于续传，不能当作模型请求号。
- 主会话调用需有匹配的调用上下文，排除子代理。Agent Runtime 通过 `SessionModelFallback` 提供已验证的调用上下文。重试、降级和结果观察限于 `CallPurpose::Primary`。选模和目录变更各自按持久化与生效时机发布。
- 仅在锁内比较状态并记录变化，释放锁后通知。不得持有同步锁跨越 `.await`。异步订阅者通过调用 ID 建立关联，不能依赖不同监听器完成的先后顺序。

### 知识路由

tags: [async]
routed_skills: [rust-async]

## Goals / Non-Goals

让插件能判断模型状态，让客户端区分等待、恢复和结束。范围为 15 个进程内事件，包含 5 个需上游提供事实的入口。不新增订阅地址、跨客户端选模同步、请求日志、自动换模策略或 UI 弹窗。

## Decisions

### 文件结构

以下列出这次行为的实现和验证入口。依赖声明、模块导出、锁文件和已存在的工具进度端口均沿用仓库的组织方式。

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| [`proposal.md`](proposal.md) | 界定本次变更与相邻能力 | `crates/core/contracts/model-selection-contracts/src/events.rs::SessionModelChanged` | 1 |
| [`design.md`](design.md) | 说明发布责任与两种交付路径 | `crates/core/plugins/model-management/cac-llm/src/plugin/public_events.rs::mappings` | 1 |
| [`specs/model-domain-events/spec.md`](specs/model-domain-events/spec.md) | 约束插件可观察的通知 | `crates/core/plugins/model-management/cac-llm/src/model_events.rs::SessionModelEvents` | 1 |
| [`specs/model-event-delivery/spec.md`](specs/model-event-delivery/spec.md) | 约束 SDK 字段、过滤与归属 | `crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sdk_event_adapter/conversions/model.rs::sdk_message` | 1 |
| [`tasks.md`](tasks.md) | 交付检查与验证记录 | `crates/core/bootstrap-runtime/tests/unit/service/public_events/model_events.rs::model_events_and_sdk_message_enter_the_bound_workspace_sse_journal` | 1 |
| [`.openspec.yaml`](.openspec.yaml) | 登记变更元数据 | `openspec/config.yaml:1-1` | 1 |

下表按场景 ID 定位实现。文件均为现有实现，本次补文档只写入上表六个文件。

| 场景 | 实现入口 | 责任 |
|---|---|---|
| M01 | [`session_model_selection.rs::notify_changed`](../../../crates/core/plugins/model-management/model-selection/src/session_model_selection.rs) | 选模提交成功后发布一次，补写元数据不重复发布 |
| M02–M03 | [`model_registry.rs::single_model_change`](../../../crates/core/plugins/model-management/cac-llm/src/model_registry.rs) | 比较发布前后的可见模型和能力，区分单项编辑、批量变更和等价刷新 |
| M02–M03 | [`model_registry.rs::replace_deployment_adapters`](../../../crates/core/plugins/model-management/cac-llm/src/model_registry.rs) | 提交生效版本，区分单条与全量 |
| M04–M06 | [`inference.rs::notify_missing`](../../../crates/core/plugins/model-management/cac-llm/src/inference.rs) | 按会话可见范围检查可用路由与获取失败 |
| M07–M09 | [`model_events.rs::observe_result`](../../../crates/core/plugins/model-management/cac-llm/src/model_events.rs) | 收到终块后记录本次调用结果。只保留脱敏后的失败信息 |
| M08 | [`model_events.rs::ModelNotifications`](../../../crates/core/plugins/model-management/cac-llm/src/model_events.rs) | 订阅已有的请求前 Hook 和运行结束通知，确认失败所属的请求和轮次 |
| M10 | [`account_events.rs::accounts_published`](../../../crates/core/plugins/model-management/model-custom/src/account_events.rs) | 比较绑定集合与生效 ID |
| M11–M13 | [`model_events.rs::thinking_saved`](../../../crates/core/plugins/model-management/cac-llm/src/model_events.rs) | 同模块的 QueueNotifications 和开关通知处理接入方输入 |
| S01–S04 | [`model.rs::session_retry`](../../../crates/core/plugins/interfaces-and-services/sdk-integration/src/plugin/sdk_event_adapter/conversions/model.rs) | 在独立模块中转换公开属性 |
| S05–S07 | [`public_events.rs::public_result`](../../../crates/core/plugins/model-management/cac-llm/src/plugin/public_events.rs) | 先判断结果开关，再筛选允许写入公开日志的内容 |

### D1-1. 按会话投递，按调用关联

例子中会话 `s1` 的请求 `r1` 第一次遇到限流，500 ms 后重试成功。例子假设 SDK 消息已启用。箭头表示因果关系，省略了正文增量。

```mermaid
sequenceDiagram
    participant M as 模型插件
    participant A as Agent Runtime
    participant B as 模型域公开投影
    participant S as SDK 接入层
    participant C as 客户端
    M->>B: session.retry_scheduled (r1, 1, 500 ms)
    B->>S: cac-llm/public.session.retry_scheduled
    S-->>C: session.error (retry=true, final=false)
    M->>B: session.model_result_ready (r1, 成功)
    B->>S: cac-llm/public.session.model_result_ready
    S-->>C: sdk.message (assistant)
    M->>A: 交付本次调用结果
    alt 需要执行工具
        A->>M: 后续模型调用使用新请求号
    else 本轮完成
        A->>S: agent-runtime/agent.completed
        S-->>C: session.completed
    end
```

[公开映射注册](../../../crates/core/plugins/model-management/cac-llm/src/plugin/public_events.rs) 为部署目录登记 `EventDelivery::Global`，为会话通知登记 `EventDelivery::Instance`。Cordis 要求同名事件使用同一个 Rust 类型。模型插件保留原始强类型事件，把筛选后的字段放入 `cac-llm/public.*` 信封，沿用原始 UUID、时间、来源和会话归属。SDK 通过 `EventMapping::envelope` 接收并按 UUID 和接收者去重。新记录在读侧转换为客户端事件。旧记录中的 `session.error` 只有带 `kind=model_retry_scheduled` 的才按模型重试转换，其余沿用运行时的兼容逻辑。

推理服务绑定时记录会话代次。模型插件在转发公开事件前检查会话 ID、工作区和代次，丢弃未绑定或绑定不匹配的通知。SDK 按当前会话绑定写入，不解析模型域的代次标签。

如果会话在模型插件检查通过后、SDK 获取绑定前重新绑定，旧通知仍可能进入新绑定。这个时间窗口内的隔离留给公共事件框架统一处理。

SDK 对工作区订阅直接输出 `{id,type,properties}`，全局订阅把同一对象放入 `payload`，同时附带 `directory`。客户端可以用下面这条重试样例判断应继续等待。

```json
{
  "type": "session.error",
  "properties": {
    "sessionID": "s1",
    "result": "error",
    "retry": true,
    "final": false,
    "attempt": 1,
    "maxRetries": 2,
    "retryDelayMs": 500
  }
}
```

上例只摘录控制字段。`attempt` 表示已安排的重试序号，从 1 开始。Provider 自动重试和失败 Hook 要求重发共用调用计数。只有实际开始下一次尝试时才增加 `attempt_count`，包括首次尝试。退避期间取消不会多算一次。成功后的 Hook 改写不产生错误提示。

### D1-2. 插件发布什么，客户端能看到什么

会话和工作区归属取自外层的 `session_id` 和 `workspace`。前 10 项已有触发路径。字段列只列业务载荷，完整类型按职责归入 [会话选模](../../../crates/core/contracts/model-selection-contracts/src/events.rs)、[目录、权限和账号](../../../crates/core/contracts/model-providers-contracts/src/events.rs) 以及 CodeAgentContracts 仓库的 `crates/model-access-contracts/src/events.rs`（模型调用与设置）。模型插件通过 `cac-llm-contracts` 复用事件外层和已有的 `AttemptObserver`。日志与业务事件共享尝试信号。日志关闭时仍能收到重试通知。表中的“仅进程内”表示不新增 SSE 类型。

| 进程内事件 | 触发和去重边界 | 主要字段 | 客户端 |
|---|---|---|---|
| `model-selection/session.model_changed` | 会话选模实际变化，内存提交或持久化成功。同值保存和后续补写不重复通知 | `provider_id?, model_id` | 仅进程内 |
| `cac-llm/catalog.updated` | 目录整体或默认路由变化 | `revision, changed_provider_ids` | 部署级映射为 `providers.refreshed`，私有目录仅进程内 |
| `cac-llm/catalog.model_updated` | 部署目录独立的单模型增删改生效，与全量刷新共享递增版本 | `provider_id, model_id, revision, capabilities?` | `catalog.model.updated` |
| `cac-llm/session.model_permission_lost` | 当前选择缺失，或调用最终收到 401、403。同一会话和模型持续失效只报一次 | `model, reason, message` | `model.permission.lost` |
| `cac-llm/session.model_permission_restored` | 之前失效的同一选择恢复可用 | `model` | `model.permission.restored` |
| `cac-llm/catalog.empty` | 准备调用时发现目录获取失败且无可用路由，持续故障只报一次 | `reason, message` | `model.catalog.empty` |
| `cac-llm/session.retry_scheduled` | 决定重试后、实际等待前 | `model_request_id, retry_number, max_retries, delay_ms, error_category` | `session.error`，`final=false` |
| `cac-llm/retry.streaming_fallback` | 内置协议请求流式输出却收到单个 JSON 响应，改用整包解码，同一调用只报一次 | `model_request_id, attempt_id, recovery_mode, reason` | `streaming.fallback` |
| `cac-llm/session.model_result_ready` | 一次调用得到成功回复或公开错误，中间尝试不触发 | `model_request_id, model_id, result` | 按开关发送 `sdk.message` |
| `cac-llm/session.request_failed` | 调用失败且执行循环确认停止，取消或继续时丢弃 | `model_request_id, attempt_count, error_category, error_message` | 复用 Agent 结算的 `session.error`，`final=true` |

另 5 项只在进程内通知。接入方须按下表提供输入，不能从请求参数或 HTTP 状态猜测业务变化。

| 进程内事件 | 接入方与输入 | 触发规则 |
|---|---|---|
| `model-custom/account.added` | 账号写入方提交生效前后两份 `ProviderAccounts` | 新增绑定使用新快照的账号 ID 与认证版本 |
| `model-custom/account.removed` | 同一 Provider 的绑定快照 | 移除使用旧快照的账号 ID 与认证版本 |
| `model-custom/account.switched` | 新快照中有实际生效的账号 | 生效 ID 改变才发布，携带可选旧 ID。密钥轮换不算切换 |
| `cac-llm-enterprise/queue.status_changed` | 适配器上报 `queue.status_changed` 扩展块，或独立驱动调用 `QueueNotifications::update` | 首次有效值或队列人数、预计等待秒数变化。每次调用只选一个上报入口 |
| `cac-llm/settings.thinking_changed` | 配置写入方调用 `ThinkingNotifications`，传会话和保存前后的布尔值 | 提交成功且值改变才发布，临时推理参数不触发 |

### D1-3. 按失效原因确认恢复

- 若还能读取其他模型，选中项缺失时报告 `model_not_in_catalog`。再次绑定到同一模型即可确认恢复。若历史记录有 Provider ID，必须同时匹配，避免同名模型误恢复。
- 401 或 403 对应 `permission_lost`。即使目录能列出该模型，也要等同一模型调用成功后再报告恢复。用户主动切换时清除原选择的失效记录，会话关闭时释放状态。
- 只有已确认发现失败、又无可用路由时才报告 `catalog_fetch_failed`。初次启动未配置模型不能据此判定获取失败。重新观察到可用路由后，下一次独立故障可以再次通知。

### D1-4. 区分调用失败和整轮失败

`cac-llm` 通过 `LoopLlmRequestPreWaterfall` 记录会话、运行、轮次与请求号，不改写请求或续推决策。模型调用出错后，插件只暂存当前请求的公开错误。收到 `AgentCompletedEvent` 后移除关联记录。只有运行失败、未中止、最后一个错误属于同一轮的 `ModelRequest` 阶段时才发布一次内部 `session.request_failed`。后续请求替换前一次记录，会话关闭时清理未完成记录。执行入口没有提供请求关联或终态错误明细时，模型域不能确认归因，跳过内部失败通知。客户端仍由运行时发布终态 `session.error`。`sdk.message` 中的 `assistant_error` 仅描述单次调用。

流式降级只复用网关已经返回的 JSON 响应，不重新发送请求，不把部分 SSE 文本和整包结果拼在一起。内部请求号不能充当 `promptID`。

### D1-5. 将协议适配与业务判定分开

- `cac-llm` 在推理服务激活时登记两条部署目录映射和六条会话映射。这八种事件的公开副本使用 `cac-llm/public.` 加原事件后缀写入日志，原始类型留给进程内订阅。SDK 读取时构造 `core-wire` 的 Properties，沿用客户端原有的协议。
- 模型重试和运行失败分别按 `cac-llm/public.session.retry_scheduled` 和 `agent-runtime/agent.failed` 选择转换函数。旧日志的 `session.error` 只登记一个兼容入口，通过 `kind=model_retry_scheduled` 识别旧模型重试，其他错误沿用原有处理。
- `model-selection` 复用主线的目录刷新协调器，按作用域合并并发刷新，在成功完成目录及辅助数据阶段后走既有通知。模型注册表只报告实际的目录变更。
- 显式刷新期间，模型注册表的整目录变化仍通知进程内订阅者。刷新协调器通过模型域的 `CatalogRefreshActivity` 提供当前刷新状态，并继续负责各阶段成功后的 `providers.refreshed`，避免客户端提前收到完成通知。工作区强制刷新同样包含部署目录的刷新。
- 个人与工作区目录变化保持 Internal。单模型通知使用提交时的能力快照，移除后快照为空。SDK 仅输出模型标识、是否仍在目录中和已知的令牌上限。
- `sdk_event_adapter/conversions/model.rs` 从外层会话绑定取值，按白名单输出上述三种 `model.*` 事件的 `session_id`。即使旧记录同时含两个会话字段，也只输出绑定值。`streaming.fallback`、`session.error` 和 `sdk.message` 的外层属性沿用 `sessionID`。
- `cac-llm` 在无头模式启用结果通知。交互模式读取 `emitSdkMessage`，默认关闭。收到 `ConfigChanged` 后更新开关。配置服务延迟加载时只更新开关，不重新登记映射。成功时只写入文本、工具调用、用量等公开字段，失败时只写入公开错误。SDK 读取事件日志并构造 `EventSdkMessageProperties`，兼容历史消息。

## Risks / Trade-offs

- 可用性去重状态只保存在当前进程。重启后持续故障可能再次通知，客户端应以当前选模与目录查询为准。
- 事件通知不保证离线期间一定到达。需要恢复状态时应查询会话，再使用已有游标续传机制。
- 账号、思考开关和排队依赖接入方。测试可验证给定输入后的事件，不能证明真实企业网关或设置界面已经调用该入口。

## Test Design

### 测试策略

单元测试通过模型流、目录快照和已绑定会话观察结果。插件集成测试通过实际 Cordis 服务及 SDK 输出口比较全局和工作区事件。测试只使用本机模拟网关，不向外部模型发送内容。

### Spec → Test 映射

按测试函数名定位各场景。`ut` 为单元测试，`sdv` 为插件集成测试。S01 使用真实事件日志夹具，S02 验证 SDK 输出服务，二者均不等同于真实客户端联调。

| 行为 | 前置 | Test Function | Type | 期望值 |
|---|---|---|---|---|
| M01 保存选模与重复写入 | 内存和持久化会话分别重复切换，另验证非法选择 | [`model_change_notifies_only_the_changed_session_after_success`](../../../crates/core/bootstrap/tests/integration/model_catalog.rs) | sdv | 同值写入、失败不通知，每次变化只通知目标会话一次 |
| M02 等价刷新与独立编辑  | 先刷新等价目录，再重命名 Provider 并编辑一条模型 | [`catalog_notification_tracks_visible_changes_and_ignores_equivalent_refreshes`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/model_registry.rs) | ut（内部） | 等价刷新无通知，后两次分别为版本 2 的快照和版本 3 的单条更新 |
| M03 单模型与批量配置 | 对比等价快照、单个模型能力变化和两个模型变化 | [`single_model_change_uses_effective_capabilities_and_excludes_batch_edits`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/model_registry.rs) | ut（内部） | 仅单个模型发生变化时报告其 ID |
| M04 无目录与有缓存的故障 R2 | 发现失败，先无路由，再有其他路由，再无路由 | [`failed_discovery_distinguishes_missing_selection_from_no_usable_catalog`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/inference.rs) | ut（内部） | 依次观察到目录为空、当前模型缺失、新一轮目录为空 |
| M05 权限拒绝与同名模型 R1 | Provider A 失权，B 的同名模型成功，A 重新出现在目录后才调用成功 | [`scoped_events_deduplicate_and_only_commit_a_terminal_model_failure`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/model_events.rs) | ut（内部） | 只在 A 成功时恢复一次，单纯目录命中不恢复 |
| M06 主动切换后原模型可用  | 选择已变更，随后原模型可用 | [`scoped_events_deduplicate_and_only_commit_a_terminal_model_failure`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/model_events.rs) | ut（内部） | 不发原选择的恢复通知 |
| M07 重试成功  | 首次限流并安排一次重试，第二次成功 | [`retry_and_final_result_share_one_logical_call_id`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/model_events.rs) | ut（内部） | 一次重试、一次成功结果，二者的请求号相同 |
| M08 继续执行与确认失败 R3 | 恢复成功、取消、工具失败、轮次不符、重复确认模型失败 | [`scoped_events_deduplicate_and_only_commit_a_terminal_model_failure`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/model_events.rs) | ut（内部） | 继续时零次，确认两次仅发布一次，尝试总数为 2 |
| M09 网关回整包 JSON R5 | 流式请求收到完整 JSON 回复 | [`prepared_chat_streams_with_or_without_tools_and_supports_json`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/https/tests.rs) | ut（内部） | 网关只收到一次请求，返回 recovered，发一次降级通知 |
| M10 账号自动回退  | 绑定从 a、b 变为 b、c，活动账号从 a 变为 b，再提交相同快照 | [`account_notifications_follow_binding_diffs_and_active_fallback_only`](../../../crates/core/plugins/model-management/model-custom/tests/unit/account_events.rs) | ut（内部） | 分别收到新增 c、移除 a、切换到 b，重复快照无通知 |
| M11 排队状态重复上报  | 同次请求两次上报 3 人、20 秒 | [`scoped_events_deduplicate_and_only_commit_a_terminal_model_failure`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/model_events.rs) | ut（内部） | 监听者只收到一次队列通知 |
| M12 账号和思考开关的提交入口  | 通过插件服务提交账号绑定和会话开关变化 | [`custom_models_follow_runtime_lifecycle`](../../../crates/core/plugins/model-management/model-custom/tests/plugin.rs) | sdv | 分别收到账号 ID 和对应会话 ID |
| M13 开关同值保存  | 连续提交关闭到关闭、关闭到开启 | [`scoped_events_deduplicate_and_only_commit_a_terminal_model_failure`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/model_events.rs) | ut（内部） | 仅开启触发一次通知 |
| M14 失败 Hook 重发 | HTTP 500 后 Hook 改写请求并重发 | [failed_hook_rewrites_the_request_body_and_retries](../../../crates/core/plugins/model-management/cac-llm/tests/unit/https/hooks.rs) | ut | 重试决定和尝试开始各一次，重发后输出完整结果 |
| S01 会话绑定与重试提示  | 已绑定会话产生调用结果、模型缺失及重试，随后未绑定会话也产生结果 | [`model_events_and_sdk_message_enter_the_bound_workspace_sse_journal`](../../../crates/core/bootstrap-runtime/tests/unit/service/public_events/model_events.rs) | ut（内部） | 工作区仅有三条记录，重试为非终态，未绑定会话不新增记录 |
| S02 两种订阅和历史字段 R4 | 当前记录与含过期会话字段的记录分别经过两个出口 | [`model_events_use_the_bound_session_once_in_workspace_and_global_frames`](../../../crates/core/plugins/interfaces-and-services/sdk-integration/tests/plugin/sdk_event_adapter.rs) | sdv | 三种模型事件只有绑定的 session_id，降级保留 sessionID，去掉多余请求号 |
| S03 重试次数和等待时间  | 第 2 次重试，最多 4 次，延迟 500 ms | [`model_conversions_validate_wire_properties_and_preserve_other_errors`](../../../crates/core/plugins/interfaces-and-services/sdk-integration/tests/plugin/sdk_event_adapter.rs) | sdv | session.error 的 retry 为 true、final 为 false，保留轮数和延迟 |
| S04 降级不冒用提示标识  | 只有内部模型请求号，无提示标识 | [`model_conversions_validate_wire_properties_and_preserve_other_errors`](../../../crates/core/plugins/interfaces-and-services/sdk-integration/tests/plugin/sdk_event_adapter.rs) | sdv | streaming.fallback 仅有 sessionID 和提示文案 |
| S05 SDK 消息默认开关  | 交互与无头模式均无显式配置 | [`sdk_message_is_opt_in_except_in_headless_mode`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/plugin/public_events.rs) | ut（内部） | 交互关闭，无头开启 |
| S06 成功结果筛选  | 包含思考、文本、工具调用和用量 | [`only_public_content_enters_the_event_journal`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/plugin/public_events.rs) | ut（内部） | 只写入文本和工具调用，思考块不会落盘 |
| S07 错误脱敏  | 超时携带上游私有原文 | [`upstream_error_body_stays_private`](../../../crates/core/plugins/model-management/cac-llm/tests/unit/plugin/public_events.rs) | ut（内部） | 只公开错误码和脱敏后的消息 |
| S08 旧会话结果 | 同一会话标识重新绑定，旧结果延迟到达 | [model_events_and_sdk_message_enter_the_bound_workspace_sse_journal](../../../crates/core/bootstrap-runtime/tests/unit/service/public_events/model_events.rs) | 集成 | 旧结果不写入新会话 |
| S09 配置延迟加载 | SSE 输出服务先于 Settings 启动 | [v2_catalog_merges_visible_contributions_after_refresh](../../../crates/core/bootstrap/tests/integration/model_catalog.rs) | 集成 | 全局订阅可建立连接并收到目录刷新事件 |
| S09 交互模式开关 | 推理服务启动后挂载 Settings，依次打开、关闭、再打开开关 | [sdk_message_follows_late_settings_and_live_changes](../../../crates/core/bootstrap-runtime/tests/unit/service/public_events/model_events.rs) | 集成 | 关闭时不记录结果，开启后每次调用只写一条消息 |
| S10 强制刷新 | 并发请求同一范围目录，包含等价读取和失败 | [forced_refresh_coalesces_and_only_completes_after_publication](../../../crates/core/plugins/model-management/model-selection/tests/unit/refresh.rs) | ut | 成功完成的合并批次通知，失败批次无通知 |
| S11 单模型变化 | 添加、移除、回放历史记录 | [deployment_catalog_events_keep_the_sdk_names_and_filter_internal_fields](../../../crates/core/plugins/interfaces-and-services/sdk-integration/tests/plugin/sdk_event_adapter.rs) | 集成 | 旧名称和字段保持兼容，不输出内部属性 |

## Review Focus

1. **R1** 同一模型 ID 在不同 Provider 下出现。旧 Provider 的权限失效不能由另一条路由的成功解除。
2. **R2** 会话从无缓存故障恢复到只有其他模型可选，随后再次断网。第二次故障要能再次通知。
3. **R3** 失败暂存后执行方继续，或终止分支重复确认。同一调用分别产生零次或一次最终失败。
4. **R4** 历史属性中的 `session_id` 和 `sessionID` 均与外层绑定冲突。两种订阅只接受绑定会话。
5. **R5** 请求声明流式，网关直接返回完整 JSON。上游仅收到一次请求，调用方取得一份完整回复。
