## ADDED Requirements

### Requirement: 模型请求各阶段发布可取消的 hook

`cac-llm` 的 HTTPS 适配器 SHALL 在请求前、请求发起、流式分片、内容块完成、用量更新、请求成功结束和请求失败时发布约定事件。每个事件的参数 SHALL 带请求级 `CancellationToken`，订阅方取消该令牌后当前模型请求 SHALL 在下一个分段边界结束为已取消。

#### Scenario: 订阅方取消流式请求
- **WHEN** `model-chunk/received` 的订阅方收到首个文本分片后调用 `args.cancellation.cancel()`
- **THEN** 模型流在交付该分片后以 `Cancelled` 终态结束，不再交付后续上游分片

#### Scenario: 请求前阻止请求
- **WHEN** `pre/model-request` 的订阅方返回带 `error` 的决策
- **THEN** 适配器不向上游发送请求，并以该错误的类别、`code` 与 `reason` 结束本次调用

### Requirement: 决策输出支持 abort 与自定义 error

所有 waterfall 决策输出 SHALL 提供 `abort: bool` 与 `error: Option<ModelHookError>`。`abort` 为真且没有 `error` 时 SHALL 以取消类别结束；`error` 存在时 SHALL 优先使用其中的类别、`code`、`reason`、状态码和建议重试间隔结束调用。

#### Scenario: 自定义错误码
- **WHEN** 订阅方返回 `ModelHookError::new("BLOCKED_BY_HOOK", "denied")`
- **THEN** 调用以错误码 `BLOCKED_BY_HOOK` 和原始原因 `denied` 结束

#### Scenario: 只要求中止
- **WHEN** 输出设置 `abort: true` 且 `error: None`
- **THEN** 调用以 `Cancelled` 类别结束

### Requirement: 请求前允许改写请求头、正文与结构化载荷

`pre/model-request` SHALL 提供编解码后的线格式请求快照，包含方法、路径、查询串、请求头、正文与是否流式；结构化路径 SHALL 额外提供 `AdapterCall`。订阅方输出中的 `request` SHALL 覆盖实际出站请求，`call` SHALL 在结构化路径重新编码。传输层受保护头 SHALL 保持拒绝。

#### Scenario: 注入请求头并替换正文
- **WHEN** 订阅方在请求前向 `request.headers` 追加 `x-hook` 并把 `request.body` 换成新字节
- **THEN** 上游实际收到该请求头与新正文

#### Scenario: 结构化载荷重编码
- **WHEN** 订阅方返回新的 `AdapterCall`
- **THEN** 适配器按新载荷重新编码并发送，线格式快照与新载荷一致

### Requirement: 流式阶段允许改写分片与块

`model-chunk/received` SHALL 对每个非终态分片派发，订阅方可替换分片；`model-block/completed` SHALL 对已完成的内容块派发，订阅方可替换正文、思考或工具调用块；`model-usage/updated` SHALL 对用量更新派发，订阅方可替换用量。任一阶段均可中止或返回错误。

#### Scenario: 改写文本增量
- **WHEN** 订阅方把 `TextDelta` 的 `text` 改成 `hello!`
- **THEN** 调用方收到文本增量 `hello!`

#### Scenario: 改写完成块
- **WHEN** 订阅方把完成的文本块改成 `block`
- **THEN** `BlockCompleted` 与最终回复中该块内容为 `block`

### Requirement: 终态允许改写响应、错误并重试请求

`post/model-request` SHALL 在成功终态提供可改写的回复视图与线格式请求快照；`model-request/failed` SHALL 在失败终态提供可改写的失败视图与请求快照。两者 SHALL 允许通过 `retry` 或 `retry_call` 改写请求体并重试，每次逻辑调用最多由 hook 触发两次重试。

#### Scenario: 失败后换请求体重试
- **WHEN** 首次上游返回 500，`model-request/failed` 订阅方返回新的 `request.body` 且允许重试
- **THEN** 适配器以新的 `attempt` 重新发送该正文，并以第二次尝试的结果结束调用

#### Scenario: 成功响应体改写
- **WHEN** `post/model-request` 订阅方替换回复内容块
- **THEN** 调用方拿到的成功终态包含替换后的内容块

### Requirement: 无订阅方或订阅方故障时保持原行为

hook 没有订阅方、或订阅方返回 `CallbackError` 时，适配器 SHALL 按原载荷继续，不得因 hook 层故障阻断模型调用。结构化和内核兼容两条路径 SHALL 使用同一套事件语义。

#### Scenario: 没有订阅方
- **WHEN** 当前代次没有注册任何模型 hook 监听
- **THEN** 请求、分片和终态与变更前一致

#### Scenario: 内核兼容路径
- **WHEN** 正式 Turn 走内核兼容分发
- **THEN** `pre/model-request` 与 `model-chunk/received` 等事件照常派发，请求头与文本增量改写生效
