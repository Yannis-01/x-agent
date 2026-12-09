## Why

联调反馈了五个上下文 LLM 接口问题：`optimize-prompt` 报「optimized prompt exceeds the length limit」与「model call failed: Timeout」；`suggestion` 恒返回 `suggestion: null`（日志 `suggestion_suppressed reason=too_few_words`）；`recap` 在已有 17 条消息时仍报 `no turn`；触发自动压缩后只收到 `compaction.started`，之后日志与事件都没有下文。

逐项定位结论：

1. **optimize 超限**：上限是 `settings.promptOptimizer.maxOutputChars`（默认 3000 字符）；没有重试；模板已注入长度提示，但提示值是按输入分档的上限（800～3000），终判却用配置值，两者在配置值小于分档值时不一致；输出 token 预算等于分档上限（经 `remaining_tokens` 传给模型，作为 `max_tokens`）。
2. **optimize 超时**：单次调用时限 `settings.promptOptimizer.timeoutMs`，默认 30000 ms，只尝试一次。Small 角色未单独配置时回落到主模型；改写调用没有关闭模型思考，思考内容占用输出预算与这 30 s。
3. **suggestion 为 null**：质量过滤的词数按空白切分，中文建议没有空白，整句算 1 个词，命中 `too_few_words`。
4. **recap no turn**：门控只按 assistant 消息的回复 ID 去重计数（排除 API 错误消息），不足 5 即 `no turn`，用户输入不计入。一次模型回复按内容块拆成多条消息（思考、正文、每个工具调用各一条），工具结果另算，所以消息条数远多于轮次；按「再发一轮就成功」的现象推断，当时是 4 轮。
5. **自动压缩无下文**：补充的 `compaction.ended` 事件显示压缩在开始约 183 s 后以 `PromptTooLong` 结束。原因已用真实模型复现确认，与上下文长度无关：摘要模型调用走流式传输，模型运行时对整个响应体有 1 MiB 的累计上限（`MAX_RESPONSE_BYTES`），摘要较长时 SSE 分块总量超过上限，调用以 `ResourceExhausted` 中断；该分类被映射成 `PromptTooLong`，引擎按「提示词过长」裁剪后重发两次，三次调用合计约 183 s。
   - 复现：126 条消息（约 6 万字符）的会话上触发压缩，模型 2.2 s 后开始应答，流式输出 50.4 s 后以 `ResourceExhausted` 中断，压缩失败；同一会话要求摘要不超过 300 字时 21 s 成功。
   - 直接向模型网关发同类流式请求（请求体 135 KB）：HTTP 200，共 7884 个分块、1548943 字节（1.48 MiB），单个分块最大 8192 字节，`finish_reason = length` 正常收尾；累计字节约在 60 s 时超过 1 MiB。厂商没有返回任何错误，截断发生在本机传输层。
   - 报告失败被推迟的另一个原因：pass 1（第 1～11 节）与 pass 2（第 12 节轨迹）用 `join` 并发，pass 1 已经失败时引擎仍要等 pass 2 返回才报告失败，轨迹调用慢或挂起时这一段等待没有任何日志。
   - 另外压缩流程被丢弃（运行取消）时在途标记不复位，该会话之后的自动压缩被静默跳过。代码中未发现确定性死锁。

## What Changes

- optimize：长度提示、输出 token 预算与终判上限对齐为同一个数（分档上限与 `maxOutputChars` 取小）；改写超限时带更严格的约束重试一次，仍超限才报错并回传原输入。
- optimize：`timeoutMs` 默认值保持 30000；改写调用经 `RequestOverrides` 的调用作用域带上思考控制，只影响这一次调用。先请求关闭思考；模型不支持关闭时网关以 `Validation` 拒绝（实测 `zhipu/glm-5.4` 返回 HTTP 400、错误码 1210），这时改为最低推理强度，仍被拒绝则不做控制。
- suggestion：词数改为中日韩感知的计数（每两个表意文字计一个词，混排的非中日韩单词段另计）；补充中文单词白名单；多句判定识别中文句末标点。
- recap：门控的轮次改为「模型回复轮次 + 用户输入轮次」，阈值仍是 5；用户发起的对话或命令消息每条计一轮，附件与压缩、回退边界不计。轮次不足时记录各类计数（debug）。
- compact：自动压缩的在途标记改由守卫在作用域结束时复位；摘要模型调用补开始、首块与结束日志（只记长度与耗时）。
- compact：摘要调用在模型已经开始输出之后以 `ResourceExhausted` 结束时，不再当作提示词过长重发，直接以 `summary response exceeded the model transport byte limit` 结束。
- compact：摘要（pass 1）失败后不再等待第 12 节的轨迹调用（pass 2），立即报告失败；轨迹调用结束或被丢弃时记录耗时。
- compact：自动压缩记录轮次开始等待与恢复的时间点（token 数、等待时长、是否成功）。
- transcript：转录行编码的其余键与嵌套键显式按键名排序。工作区启用 `serde_json/preserve_order` 后，原有的三个「其余键按键名排序」用例在 master 上失败。

未纳入本次改动、需要另行处理：模型运行时对流式响应的 1 MiB 累计上限（`crates/common/model-inference-support/src/sse.rs`）是摘要被截断的直接原因，该文件不在上下文领域的改动范围内，需模型运行时负责人调整或由用户授权。

## Capabilities

### New Capabilities

- `context-llm-endpoint-fixes`：optimize 限长与思考控制逐级尝试、suggestion 中文过滤、recap 轮次口径与诊断、自动压缩在途守卫、摘要调用可观测性、截断快速失败、摘要失败后不等待轨迹调用、转录行键序稳定。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

改动限于 `crates/core/plugins/context-management/session-management` 的 `context_prompt_optimize`、`context_prompt_suggestion`、`context_recap`、`compact_auto`、`compact_llm` 模块及其 `tests/`。不改契约 crate、HTTP 路由、wire DTO、模型运行时与 bootstrap；`session-management` 新增对工作区内契约 crate `model-providers-contracts` 的依赖。recap 的轮次口径（计入用户输入）与设计稿 `countLlmTurns` 不同，设计稿待同步。
