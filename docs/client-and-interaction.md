# CodeAgent 客户端与交互

## 客户端 API 与事件协议

目标由 `cordis-kernel` 托管服务接入与事件分发插件。TUI、Web、Desktop、Welink 和 Pet 继续通过同一个服务端的公开契约接入，SDK 可选。Turn 能力选择、审批复核和插件路由由服务端处理。状态面板使用公开的就绪、降级与维护状态，服务端运行时实现沿用现有协议兼容规则。[系统逻辑视图](codeagent-architecture.md#35-系统逻辑视图)

### HTTP API

公共 HTTP API 使用路径版本，当前版本为 `/api/v1`。不兼容变更提升主版本，兼容字段在同一版本中追加。

| 方法 | 路径 | 作用 |
|---|---|---|
| POST | `/api/v1/sessions` | 创建会话 |
| GET | `/api/v1/sessions/{session_id}` | 查询会话快照 |
| POST | `/api/v1/sessions/{session_id}/turns` | 提交 Turn |
| POST | `/api/v1/turns/{turn_id}/cancel` | 取消 Turn |
| POST | `/api/v1/approvals/{approval_id}/respond` | 提交审批决定 |
| GET | `/api/v1/sessions/{session_id}/events` | 读取持久事件 |
| GET | `/api/v1/sessions/{session_id}/events?cursor={cursor}` | 从指定 Session 的持久游标续订事件 |
| GET | `/api/v1/sessions/{session_id}/artifacts` | 分页查看当前会话已发布的托管文本产物 |
| GET | `/api/v1/sessions/{session_id}/artifacts/{artifact_id}` | 读取已校验的单个产物，用于预览或下载 |
| GET | `/api/v1/notifications` | 查询当前主体待确认的通知 |
| POST | `/api/v1/notifications/{notification_id}/acknowledge` | 确认已查看指定通知 |

所有写操作携带 `idempotency_key`。响应包含 `request_id`、资源版本和可继续使用的事件游标。错误响应使用 JSON 对象并兼容 Problem Details 字段。

```json
{
  "type": "https://codeagent/errors/permission_denied",
  "title": "Permission denied",
  "status": 403,
  "code": "permission_denied",
  "detail": "The requested capability is not allowed",
  "instance": "/api/v1/turns/turn-123",
  "request_id": "req-123",
  "retryable": false,
  "details": {}
}
```

### WebSocket

WebSocket 用于双向控制和实时流。

```text
client → subscribe(session_id, cursor)
client → submit_turn(input, idempotency_key)
client → cancel_turn(CancelTurn)
client → approval_decision(ApprovalDecision)
server → snapshot(snapshot, cursor)
server → event(event_id, durability, sequence/stream_sequence, type, payload)
server → turn_completed(turn_id, outcome)
server → error(request_id, category, retryable)
```

### SSE

SSE 用于只读事件订阅和轻量消费端接入。客户端通过 HTTP 获取快照并提交请求，通过持久事件的 `Last-Event-ID` 或绑定 Session 的 cursor 续传。实时 Token 和进度信号可以在断线后丢失，持久事实必须通过 cursor 补齐。

```text
event: TurnCompleted
id: session-1:100
data: {"durability":"durable","cursor":"session-1:100","sequence":100}

event: ToolProgress
data: {"durability":"transient","stream_sequence":101,"payload":{}}
```

### 共享事件 Envelope

WebSocket 和 SSE 使用同一事件 Envelope。传输层改变封装方式，事件 ID、持久事件顺序、游标、持久性标记、版本和 payload 保持一致。实时信号使用连接内 stream_sequence，不承担持久续订语义。

```json
{
  "event_id": "evt-101",
  "sequence": 101,
  "stream_sequence": null,
  "event_type": "turn.progress",
  "event_version": 1,
  "session_id": "session-1",
  "turn_id": "turn-1",
  "cursor": "cursor-101",
  "durability": "durable",
  "occurred_at": "2026-11-22T10:00:00Z",
  "payload": {}
}
```

### 事件顺序

持久事件只按 Session 提供单调递增 sequence，不承诺跨 Session 或按 Turn 的全局顺序。实时信号使用连接内 `stream_sequence`，不参与持久 cursor。客户端收到重复事件时按 event_id 去重，游标失效时重新读取快照。

### 控制权

单用户本机服务中，连接默认属于本机用户。同一会话的多个消费端可以同时订阅，但取消、审批和输入提交必须经过服务端的请求权限和会话状态校验。多个消费端同时提交控制请求时，服务端按请求接纳顺序串行处理，版本不匹配返回 `conflict`，不能依据旧快照覆盖新状态。


## API 认证设计

### 本机连接

服务端绑定回环地址，客户端使用设备注册凭据换取短期会话令牌。令牌绑定用户、设备、过期时间和权限范围。

首次启动由本机 CLI 或受信任的桌面启动器完成设备注册。服务端只把随机令牌的哈希、设备标识、权限范围、签发时间、过期时间和撤销时间写入 `access_tokens`，明文令牌只返回一次并保存到 OS Keychain。服务端重启通过实例 epoch 使旧令牌失效，客户端重新注册设备后换取新令牌。

浏览器状态面板不直接读取 OS Keychain。CLI 或桌面启动器向服务端申请一次性浏览器引导 nonce，nonce 绑定 Origin、设备和 60 秒有效期，浏览器通过本机 POST 换取短期会话令牌。令牌不放入 URL，也不写入普通页面日志。

本机使用 `codeagent-client browser code` 签发连接码。托管服务使用专用系统凭据槽，手动启动使用可信启动器凭据。CLI 返回对应的设备标识、源地址、连接码和到期时间。将设备标识及连接码填入对应本机 Web 页即可兑换。专用签发凭据只用于签发，浏览器兑换后的读写凭据由服务端重新签发。

### 请求校验

每个 HTTP、WebSocket 和 SSE 请求校验令牌、Session 归属、操作权限和请求上下文。SSE 连接也必须经过认证，不能只依赖 URL 中的 Session ID。浏览器写请求必须检查 Origin 并使用 CSRF 令牌，WebSocket 握手必须检查 Origin 和令牌。

### 令牌撤销

服务端重启、设备注销、用户主动退出或安全事件发生时撤销令牌。撤销记录保存到本机状态存储，连接层收到撤销状态后关闭实时通道。

Web 的「注销本次凭据」和 `codeagent-client credential logout` 只撤销当前请求的短期令牌。同设备的其他令牌保持有效。浏览器请求使用原会话的同源 CSRF proof，「断开连接」用于结束当前页面连接。原生可信启动器可用 `codeagent-client credential revoke-device <device-id> --confirm` 撤销本机用户的整个设备。设备撤销同时停用该设备的所有令牌和待兑换引导。SQLite 提交撤销后唤醒现有 SSE 和 WebSocket 即时复验，定时复验仍负责处理自然过期和会话归属变化。

### 首版本机传输

首版只绑定 `127.0.0.1` 和 `::1`，使用 HTTP、WebSocket 和 SSE 传输，认证依赖短期不透明令牌。浏览器状态面板必须校验 Origin，写请求使用 CSRF 防护和同源策略。远程连接和非回环部署不属于首版，启用时必须切换到 HTTPS/WSS 并增加证书和远程身份设计。


## 客户端 SDK 设计

### 定位

SDK 是公开协议的客户端封装，负责连接、认证、请求、事件订阅、游标续传和错误转换。SDK 不复制 Agent Kernel、Turn 状态机或插件运行时。

### 核心接口

```text
connect()
create_session()
submit_turn()
subscribe_events()
resume_events(cursor)
cancel_turn()
approve_action()
get_snapshot()
close()
```

### 事件处理

SDK 对 WebSocket 和 SSE 暴露统一 Event Envelope。SDK 维护最近游标，连接中断后先请求快照，再续订游标之后的事件。

### 客户端类型

TUI、Desktop、Web、Welink 和 Pet 都使用同一公开契约。各客户端只实现交互和展示差异，不拥有服务端执行事实。


## 消费端能力矩阵

| 能力 | TUI | Web | Desktop | Welink | Pet |
|---|---|---|---|---|---|
| 版本安排 | 当前版本 | 当前版本 | 后续版本实现 | 后续版本实现 | 后续版本实现 |
| 提交输入 | 支持 | 支持 | 支持 | 支持 | 支持 |
| 流式输出 | 支持 | 支持 | 支持 | 支持 | 支持 |
| 工具审批 | 命令交互 | 页面交互 | 原生对话框 | 消息卡片 | 交互卡片 |
| Session 管理 | 基础 | 完整 | 完整 | 基础 | 基础 |
| 状态面板 | 命令查看 | Web UI | 可嵌入 | 页面入口 | 状态摘要 |
| 事件续订 | 游标续订 | 自动重连 | 自动重连 | 平台重试 | 自动重连 |
| 文件/产物 | 路径和摘要 | 下载和预览 | 本地关联 | 附件引用 | 摘要和链接 |

客户端按事件类型自行渲染 Token、工具进度、审批、状态和错误事件。客户端能力差异只影响交互和展示，权限、Turn 状态、插件调用和持久事实由服务端统一管理。

逐行 TUI 将验证通过的 Token 和工具进度标为临时。检测到 Token 索引缺片时标明连续后缀的起点。断线重连清空临时索引，快照重建后再按新连接的 `stream_sequence` 读取实时信号。完整助手正文来自已提交的助手消息。


## 客户端重连设计

### 重连流程

```text
连接断开 → 重新认证 → 请求 Session 快照
→ 提交最近 cursor → 校验 sequence
→ 回放快照之后的事件 → 恢复实时订阅
```

客户端总是先获取 Session 快照，再使用最近 cursor 续订。快照提供一致的基线，cursor 只负责补齐快照生成后发生的事件。

### 游标失效

游标失效时，服务端在原有错误响应中可同时返回 `snapshot` 与 `cursor`。两者只描述请求路径所指、当前凭据有权读取的 Session。游标取快照的最后事件序号，避免跳过快照后的事实。Web、SDK 和 TUI 在核对会话与序号后替换本地投影，从返回的游标恢复。旧服务、过大的控制回执或不完整的恢复字段沿用独立快照查询。Session 隔离仍停止订阅，等待恢复复验。

### 控制请求

重连期间重复提交使用 idempotency_key 去重。取消、审批和输入提交必须重新校验当前 Turn 版本，不能根据旧客户端状态直接执行。

TUI 在本次进程内保留当前会话最近的至多 64 条可重试或回执未确认的提交。重连完成后再次输入完全相同的文本，会沿用原请求标识和幂等键。收到成功回执后，再次输入同一文本将发起新的提交。会话隔离时清除待重试命令。

`SubmitTurn` 返回 `409 conflict`、显式 `retryable: false` 并回显原 `request_id` 时，服务已确认原幂等键被其他请求使用。TUI 清除相应的待重试记录，等待用户再次输入后发起新请求。认证拒绝、暂时不可用和缺少上述关联证据的冲突会保留先前未收到回执的原提交。


## 状态面板设计

### 展示范围

状态面板展示服务端健康、Cordis Runtime、插件版本、Worker 状态、Session、活动 Turn、事件积压、SQLite 使用量、备份状态和安全事件。

可信启动器可查看 SSE、原生 WebSocket 和浏览器 WebSocket 的服务端投递积压。面板分别显示已采样连接数、待投递持久事件总数及单连接最大值，并区分零积压和缺少观测。序号在服务端交付持久帧后推进。

### 控制操作

用户可以查看插件详情、停止非关键插件、触发健康检查、导出 Session、执行备份和查看恢复状态。升级、回滚、删除和密钥操作需要二次确认并写入审计。

连接就绪且服务公布 `manual_health_check` 时，Web 状态面板提供手动检查按钮。结果在当前连接中显示进程、Cordis、SQLite 和已登记插件的状态。已配置的本机模型可另外显示探测结果。插件结果标出主动探测或状态观察，并提示列表是否截断。维护或断开连接时取消等待并清除本次结果。连接恢复后可重新发起检查。

具备诊断导出能力的本机服务在就绪时提供「导出诊断包」。用户在独立对话框内确认生成，浏览器核对回执、同源下载地址、文件大小和 ZIP 的 SHA-256，校验通过后才显示「保存诊断包」。本机保存由浏览器处理，面板不会上传归档。

可信启动器使用本机令牌连接时，面板提供「停止服务」和独立确认对话框。提交确认后，服务端进入与系统退出信号相同的排空流程。面板收到回执即断开并显示「已请求停止」，完成状态由本机状态文件记录。

状态响应为当前连接声明 `can_create_backup` 后，面板显示「创建全量备份」。用户在独立对话框确认后提交原请求和短期令牌，成功时显示经核验的完成时间、字节数和 SHA-256。网络中断且结果未知时，重试沿用原确认，避免重复备份。断开连接或进入维护后关闭对话框并丢弃旧连接的回执。已提交的服务端操作由备份调度器处理。

### 数据来源

状态面板读取只读 Observation、Health Service、TaskStateStore 和审计投影。面板不能直接修改 Registry、SQLite 表或插件路由。

已认证的 `GET /api/v1/status` 在本机服务中返回可选的 `observations`。`cordis` 从已装配的 Fiber 句柄读取 `active_fibers`、`pending_fibers`、`transitioning_fibers`、`unavailable_fibers`。读取只获取当前发布的生命周期状态。`activity` 是全局运行槽位和待执行的持久队列计数，字段为 `active_turns`、`queued_turns`。等待审批、暂停和对账中的槽位仍占活动计数。`sqlite` 提供逻辑页 `allocated_bytes` 和 `reusable_bytes`，同一读事务内以 `page_count`、`page_size` 和 `freelist_count` 计算。面板用两值之差展示已用逻辑页，磁盘 WAL、备份和附件占用另计。

Rust SDK 和 `codeagent-client server status` 保留与当前凭据相关的 `can_stop`、`can_logout` 和 `can_create_backup` 字段。旧服务省略写能力时，客户端默认关闭对应入口。缺少 `can_logout` 表示服务未公布当前凭据的注销能力。

活动计数仅在就绪模式提供。维护模式可显示 Cordis 和当前诊断数据库的 SQLite 用量。读取失败时省略对应数据，旧服务可省略整组字段。聚合响应不含数据库路径、会话标识或用户内容。全局待执行队列与消费端事件游标是不同的统计口径。

首版状态面板采用本地 Web UI，通过本地 WebSocket 和 SSE 连接服务端。面板复用公开事件 Envelope 和本机认证，不建立独立的状态协议。

服务公布 `browser_websocket_events` 时，已兑码的浏览器设备可以通过短期票据优先建立只读 WebSocket。设备使用同源 Bearer 和 CSRF 请求票据，握手的子协议列表传递票据。持久游标仍从会话快照和已交付事件确定。WebSocket 不可用时，工作台按已公布能力使用 SSE 或 HTTP 分页。浏览器写操作继续走已认证的 HTTP。

会话视图从当前 Session 的快照显示创建时记录的保留截止时间，按浏览器本地时区显示。历史记录缺日期时省略这一项。显示日期不触发归档或删除。


## 通知设计

### 通知类型

- 审批请求
- Turn 完成或失败
- 插件健康异常
- 备份失败
- 安全事件
- 服务进入维护状态

### 通知内容

通知包含级别、标题、Session 或 Turn 摘要、时间、状态面板入口和建议动作。通知不包含凭据、完整提示词、敏感文件内容和未经授权的工具参数。

### 消费端处理

服务端只对审批请求、Turn 或插件失败、安全事件和维护状态发送通知。TUI、Web、Desktop、Welink 和 Pet 按自身交互方式渲染。重复通知使用 event_id 去重，普通 Token 和进度事件只进入事件流，不触发系统通知。


## 通知确认设计

### 需要确认的通知

审批请求、关键插件停用、服务进入维护、数据删除、插件升级和回滚通知需要用户确认或明确查看状态。

### 确认记录

确认包含 event_id、主体、设备、时间、动作和当前资源版本。重复确认按 event_id 幂等处理。

未确认的审批、删除、升级、回滚和维护通知记录在状态面板中，直到用户确认、资源状态改变或通知过期。服务端不因为未确认而自动批准、删除、升级或回滚。

消费端在能力清单包含 `notification_inbox` 时调用 `GET /api/v1/notifications`。使用 `next_after` 继续翻页，从首页重新加载可以发现新增提醒。列表只返回当前主体下仍待处理的通知，`session_id` 和 `turn_id` 为空时使用服务级入口展示。会话事件流可触发列表刷新，通知本身以通知接口的结果为准。

当服务进入维护状态时，状态面板继续通过 `/api/v1/status` 显示警告。通知列表只显示当前维护告警。可信本机启动器可确认已查看。托管服务向当前系统用户的凭据库发布独立的短期维护凭据，供 CLI 和 TUI 使用。原生 CLI 首次认证失败时，会对 `server status` 和 `notification` 命令读取维护凭据。使用系统凭据的 CLI 在提交通知确认前读取服务状态。服务已进入维护时，CLI 使用独立凭据确认当前告警。确认后继续保留维护状态和诊断入口。浏览器和恢复快照里的设备凭据不能提交维护确认。服务恢复后，消费端重新读取正常收件箱。

`codeagent-tui maintenance` 使用 `CODEAGENT_ADDRESS` 对应的系统短期维护凭据。进入后可用 `/status` 查看状态、`/notifications` 查看当前维护告警、`/notification-read <通知 ID>` 确认刚查看的告警。每次请求重新读取凭据，以适应轮换。普通会话一旦观察到维护状态即结束，丢弃已缓存的会话和审批信息。恢复到可写状态后用 `codeagent-tui open <会话 ID>` 重新连接，由服务重新提供快照和事件位置。

TUI 的 `/status` 显示已验证的全量备份时间和最近一次恢复到只读维护的实测耗时。正常会话还会通过现有只读备份端点查询当前会话的恢复游标及可核验的事件损失时间区间。时间统一以 UTC 显示。维护入口继续使用窄权限的服务状态数据。

Web 收到运行中主库故障状态后保留 P1 告警和只读状态指引，取消未完成的恢复报告请求。服务重启并运行启动恢复检查后，Web 按新状态提供报告读取入口。

用户查看后，消费端向 `POST /api/v1/notifications/{notification_id}/acknowledge` 提交该条目原有的 `event_id`、`resource_version`，以及 `request_id` 和 `idempotency_key`。主体和设备取自当前凭据，浏览器沿用同源和 CSRF 校验。确认成功后刷新收件箱。`409` 表示展示的通知可能过期或资源版本已变化，消费端重新加载后再让用户确认。

需要在维护期间或会话删除后查看全局通知时，使用 `codeagent-client notification list`。CLI 按该条目已展示的通知标识、事件标识和资源版本执行 `notification acknowledge`，同一请求可原样重试。

### 无需确认的通知

普通 Turn 完成、非关键插件健康恢复和一般进度事件进入事件流，不触发系统通知确认。


## 审批交互设计

### 审批请求

审批请求包含主体、Session、Turn、插件、工具、动作、参数摘要、风险等级、过期时间和取消状态。完整敏感参数通过引用展示给有权限的消费端。

### 客户端展示

消费端展示动作、目标资源、风险说明、权限范围和有效期。客户端只提交批准、拒绝或取消，不直接执行工具。

消费端以 Session 快照为基线，通过 `GET /api/v1/sessions/{session_id}/approval` 读取当前待审批摘要和等待版本。用户核对动作、权限和有效期后，通过现有运行时审批接口提交决定。会话所有权和等待版本由服务端复核，浏览器写请求使用一次性连接码兑换得到的 CSRF proof。

审批决定返回显式不可重试的 `503` 时，Web 工作台关闭决定按钮，等待用户刷新持久状态。没有回执的通信故障和服务明确允许重试的争用沿用原决定与幂等命令。

### 超时处理

审批过期后 Turn 暂停并保留恢复入口，避免在用户未确认时自动执行高风险动作。恢复时重新检查 Policy、审批有效期、插件版本和预算，不能直接复用过期决定。

正常运行的 Web 工作台可从当前会话的 Turn 列表显式恢复普通暂停或符合执行槽条件的失败 Turn。命令绑定最新版本并核验返回的 Turn 身份和推进版本。等待审批、有审批检查点或待对账的 Turn 继续走各自的状态处理流程。

调度器在审批窗口或原 Turn 时限到期后校验等待版本、主体、工作区和签名，原子写入 `TurnApprovalExpired` 并暂停 Turn。在原 Turn 总时限尚未耗尽时，受信任启动器可通过 `POST /api/v1/approvals/{approval_id}/renew` 以当前暂停版本、请求标识和幂等键重新申请审批。服务核对原签名、当前 Policy、模型配置和剩余预算，原子换发新审批标识。已完成步骤、原预算和总时限随检查点保留。旧决定不会授权新调用，原 Turn 时限已耗尽时拒绝重新申请。

可信原生操作者可使用 `codeagent-client approval candidates` 查看仍有原 Turn 时间的续期候选。该命令使用系统审批凭据，并且只输出会话、Turn、原审批和当前暂停版本。若回执含 `next_after`，使用 `codeagent-client approval candidates <next_after>` 继续查询，即使当页为空。取得候选后仍需显式执行 `approval renew`。普通 Web 和 TUI 继续接收续期后的审批通知和事实。


## 审批安全设计

### 审批绑定

审批绑定主体、Session、Turn、插件、工具、参数摘要、权限范围和过期时间。参数发生变化时，原审批不能复用。

### 消费端响应

审批响应必须通过已认证连接提交。服务端检查审批状态、请求主体和当前 Turn 版本，再提交 Approved、Denied 或 Cancelled 事实。

### 风险升级

工具风险等级提升、参数范围扩大、插件版本变化或 Policy 版本变化时，原审批失效，Turn 重新进入 WaitingApproval。


## Session 生命周期设计

### 状态

```text
Created → Active → Idle → Archived
Active → Deleting → Deleted
Active → Recovering → Active | Suspended | RecoveryError
RecoveryError → Recovering | Suspended
```

Session 由用户手动归档。进入 Archived 后不再接收新 Turn，但可以查询、导出或恢复。Deleted 只保留最小删除审计事实。

### 关闭规则

关闭消费端不会关闭 Session。服务端根据活动 Turn、队列、备份和恢复状态决定是否保持 Session 活跃。

### 分支

分支继承父 Session 的快照和引用信息，独立保存消息、Turn、调用账本和附件引用。首版不支持合并。


## Session 分支设计

### 分支用途

Session 分支用于在不修改原始领域事实的情况下尝试不同输入、Provider、工具策略或上下文组合。分支继承来源 Session 的只读快照和配置摘要。

### 分支字段

```text
branch_id
session_id
parent_branch_id
fork_event_id
config_snapshot_id
plugin_versions
created_at
```

### 首版范围

首版只支持创建分支和独立运行，不支持分支合并。分支结果可以导出、查看和引用，主分支不会被实验分支直接修改。

### 写入规则

新输入只能写入当前分支。父分支事实不可被子分支修改。合并需要生成新的领域事实并经过冲突检查，不能直接覆盖历史事件。

创建时可指定同一 Session 的父分支及其持久切点。切点须是绑定到父分支 Turn 的 v1 事件，或父分支自身的创建事件。对话历史只继承截至切点已完成的消息对。显式 `genesis` 或省略切点时从空对话开始。父分支的配置快照标识和插件版本集合随子分支创建固定。

### 恢复规则

恢复时使用分支的配置快照和插件版本集合。原始分支与实验分支的调用账本和附件引用分别记录。


## Session 串行调度设计

### 调度规则

同一 Session 同一时刻只允许一个活动 Turn。后续输入按接纳顺序排队。取消当前 Turn 后，队列中的下一项只有在取消事实提交完成后才能运行。

每个 Session 的默认接纳上限为 8，活动 Turn 和待执行项共享这一上限。Profile 可以收紧上限。队列达到上限后，新的输入直接返回 `queue_full`，不创建 Turn，不写入待执行队列。HTTP 与 WebSocket 的拒绝结果均在 `details.queue_capacity` 中返回实际生效上限的十进制字符串，同时设置 `retryable: true`。

### 队列记录

```text
queue_id
session_id
request_id
sequence
input_reference
idempotency_key
admitted_at
state
```

### 幂等和控制

重复 idempotency_key 返回原请求结果。取消操作按 Turn 绑定，不能误取消队列中的其他输入。服务端重启后从 SQLite 恢复队列和活动 Turn，再按调用账本决定继续、暂停或对账。


## CLI 与本地运维设计

### CLI 命令

```text
codeagent server start
codeagent-client server status
codeagent-client server health-check
codeagent-client session list [--after <会话ID>]
codeagent-client session export <id> --output <zip-path>
codeagent plugin list
codeagent-client plugin status <插件ID>
codeagent-client plugin health <插件ID>
codeagent plugin upgrade <package>
codeagent backup create
codeagent recovery status
codeagent-client recovery report
```

CLI 通过 Axum 提供的本机 API 调用服务端，使用 OS Keychain 中保存的本机短期不透明令牌。CLI 不直接打开 SQLite、不直接修改插件路由、不绕过 Policy 和审计。

`recovery report` 使用可信启动器的原生凭据输出脱敏的逐会话恢复证据。普通客户端仍使用 `recovery status` 读取汇总。

`session list` 的 JSON 摘要可包含 `retention_until`，以 RFC 3339 UTC 格式表示服务端记录的保留截止时间。Web 会话目录将该值显示为本地时间。旧服务、缺少有效截止时间的历史记录不显示此项。

`server health-check` 在服务公布 `manual_health_check` 时，以具备写权限的普通本机凭据或可信启动器凭据向 `POST /api/v1/status/health-check` 发送 `{}`。服务检查已登记组件，CLI 输出完整 JSON 报告。报告中的插件结果区分 `probe` 主动探测与 `observation` 状态观察。

`plugin health <插件ID>` 先执行同一次服务级检查，再在 CLI 内按插件标识筛选。输出标记 `scope: service` 并包含匹配的 `plugin` 与 `plugins_truncated`，请求中没有插件标识。结果正常返回时退出码为 0，即使报告中有降级或超时。能力缺失、检查请求失败，或过滤后没有该插件时退出码为 1，在标准错误说明原因。列表已截断时会提示该情况。原 `plugin status <插件ID>` 仍通过 `GET /api/v1/plugins/{plugin_id}/runtime` 被动读取运行状态。

CLI 导出会话时先读取当前版本，再提示输入 `yes` 确认。确认后以同一个幂等命令取得短期 ZIP 下载句柄，将文件保存到用户指定路径。目标文件已存在时拒绝覆盖。Web 工作台使用独立确认对话框，确认后交由浏览器保存 ZIP。

服务公布 `session_artifacts` 时，Web 工作台提供当前会话的托管产物目录。每个条目显示产物标识和内容摘要，可按需预览纯文本或另存为 `{artifact_id}.txt`。切换会话或注销时丢弃原目录和预览。单产物读取使用当前会话的读权限。

TUI 的 `/artifacts` 通过相同的授权目录列出当前会话的 `{artifact_id}.txt` 和内容摘要。`/artifacts next` 使用服务返回的分页位置。重连后重新从首屏查询。终端仅请求产物元数据。

### 运维权限

状态查询权限最低。插件升级、回滚、数据删除、密钥轮换和恢复操作需要二次确认，并写入审计。


## 协议消息设计

### 消息分层

| 层级 | 消息 | 传输 |
|---|---|---|
| HTTP Command | 创建 Session、提交 Turn、取消、审批 | HTTP `/api/v1` |
| Event Envelope | 领域事实投影、快照、进度和完成事件 | WebSocket / SSE |
| Worker RPC | 握手、能力、调用、流、取消和健康 | Protobuf/gRPC |
| Internal DTO | Kernel、Application、Store 间的类型化对象 | Rust 内部调用 |

### Envelope 要求

每条跨边界消息包含 protocol_version、message_type、request_id、trace_id、session_id、turn_id 和 payload。事件消息额外包含 event_id、event_version、durability 和 payload，持久事件再包含 Session 内 sequence 和 cursor，实时信号使用 stream_sequence。

### 兼容处理

未知可选字段必须忽略。未知消息类型返回结构化错误或跳过。协议主版本不兼容时拒绝握手，并返回支持的版本范围。
