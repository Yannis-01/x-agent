## Why

联调反馈了五个上下文 LLM 接口问题：`optimize-prompt` 报「optimized prompt exceeds the length limit」与「model call failed: Timeout」；`suggestion` 恒返回 `suggestion: null`（日志 `suggestion_suppressed reason=too_few_words`）；`recap` 在已有 17 条消息时仍报 `no turn`；触发自动压缩后只收到 `compaction.started`，之后日志与事件都没有下文。

逐项定位结论：

1. **optimize 超限**：上限是 `settings.promptOptimizer.maxOutputChars`（默认 3000 字符）；没有重试；模板已注入长度提示，但提示值是按输入分档的上限（800～3000），终判却用配置值，两者在配置值小于分档值时不一致；输出 token 预算等于分档上限（经 `remaining_tokens` 传给模型，作为 `max_tokens`）。
2. **optimize 超时**：单次调用时限 `settings.promptOptimizer.timeoutMs`，默认 30000 ms，只尝试一次。Small 角色未单独配置时回落到主模型，输出 800～3000 token 时 30 s 不够。
3. **suggestion 为 null**：质量过滤的词数按空白切分，中文建议没有空白，整句算 1 个词，命中 `too_few_words`。
4. **recap no turn**：按 assistant 消息的回复 ID 去重计数（排除 API 错误消息），不足 5 轮即 `no turn`。一次模型回复按内容块拆成多条消息（思考、正文、每个工具调用各一条），工具结果另算，因此 17 条消息通常只有 2 轮左右。判定符合设计，缺的是可诊断的日志。
5. **自动压缩无下文**：引擎内的摘要模型调用最长 300 s，期间没有任何日志；压缩流程被丢弃（运行取消）时在途标记不复位，该会话之后的自动压缩被静默跳过。代码中未发现确定性死锁。

## What Changes

- optimize：长度提示、输出 token 预算与终判上限对齐为同一个数（分档上限与 `maxOutputChars` 取小）；改写超限时带更严格的约束重试一次，仍超限才报错并回传原输入。
- optimize：`timeoutMs` 默认值由 30000 调整为 120000，配置项不变。
- suggestion：词数改为中日韩感知的计数（每两个表意文字计一个词，混排的非中日韩单词段另计）；补充中文单词白名单；多句判定识别中文句末标点。
- recap：轮次不足时记录轮次数与消息数（debug），判定规则不变。
- compact：自动压缩的在途标记改由守卫在作用域结束时复位；摘要模型调用补开始、首块与结束日志（只记长度与耗时）。

## Capabilities

### New Capabilities

- `context-llm-endpoint-fixes`：optimize 限长与时限、suggestion 中文过滤、recap 轮次诊断、自动压缩在途守卫与摘要调用可观测性。

### Modified Capabilities

无已发布的 openspec/specs 条目。

## Impact

改动限于 `crates/core/plugins/context-management/session-management` 的 `context_prompt_optimize`、`context_prompt_suggestion`、`context_recap`、`compact_auto`、`compact_llm` 模块及其 `tests/`。不改契约 crate、HTTP 路由、wire DTO、模型运行时与 bootstrap。`optimize` 的默认时限偏离设计稿的 `{timeoutMs:30000}`，设计稿待同步。
