## Purpose

规定上下文 LLM 接口（optimize、suggestion、recap）与自动压缩在本次修复后的可观察行为：长度与时限口径一致、中文建议不被误杀、轮次不足可诊断、自动压缩不因流程被丢弃而永久失效。

## ADDED Requirements

### Requirement: Optimize length limit is one number

`optimize-prompt` SHALL 使用同一个输出上限作为提示词里的长度提示、模型输出 token 预算，并且该上限 SHALL 不超过 `settings.promptOptimizer.maxOutputChars`；最终文本的长度终判 SHALL 继续以 `maxOutputChars` 为准。

#### Scenario: Configured cap below the tier limit
- **WHEN** `maxOutputChars` 为 500 且输入长度落在分档上限为 900 的档位
- **THEN** 提示词写明「长度限制：500 characters」，模型的输出 token 预算为 500

#### Scenario: Default cap above the tier limit
- **WHEN** `maxOutputChars` 为默认值 3000 且输入为 19 个字符
- **THEN** 提示词写明「长度限制：800 characters」，模型的输出 token 预算为 800

### Requirement: Oversized rewrite is retried once

`optimize-prompt` SHALL 在改写结果（含回拼的斜杠前缀与引用）超过 `maxOutputChars` 时，附带更严格的长度约束重试一次模型调用；重试结果仍超限时 SHALL 返回 `OptimizeError::OutputTooLong` 并携带原输入，不得截断结果。

#### Scenario: Retry succeeds
- **WHEN** 第一次改写为 3001 个字符、第二次改写为「Fix login.」，输入为「fix the login flow」
- **THEN** 返回 `Ok("Fix login.")`，模型被调用 2 次，第二次提示词包含「上一次改写」与「3000 characters」，第一次提示词不包含「上一次改写」

#### Scenario: Retry still oversized
- **WHEN** 两次改写均为 3001 个字符
- **THEN** 返回 `Err(OutputTooLong { original: "fix the login flow" })`，模型被调用 2 次而不是 3 次

### Requirement: Optimize default timeout

`settings.promptOptimizer.timeoutMs` 未配置时，`optimize-prompt` 的单次模型调用时限 SHALL 为 120000 ms；配置了该值时 SHALL 使用配置值。模型调用失败（含超时）SHALL 不重试。

#### Scenario: Default timeout
- **WHEN** 配置整键缺失
- **THEN** `PromptOptimizerConfig::default().timeout_ms` 为 `120000`

### Requirement: CJK-aware suggestion filtering

suggestion 的质量过滤 SHALL 按词数判断而不是按空白切分数量判断：一个空白分隔段里每两个中日韩表意文字计一个词（不足两个按一个计），其中的非中日韩字母数字连续段每个计一个词，没有任何计数单位的段计一个词。

#### Scenario: Chinese sentence passes
- **WHEN** 候选为「继续修复登录问题」
- **THEN** 不被过滤

#### Scenario: Chinese single word outside the allowlist
- **WHEN** 候选为「修复」
- **THEN** 以 `too_few_words` 过滤

#### Scenario: Chinese single word inside the allowlist
- **WHEN** 候选为「继续」
- **THEN** 不被过滤

#### Scenario: Mixed script token
- **WHEN** 候选为「修复login问题」
- **THEN** 按 3 个词处理，不被过滤

#### Scenario: Chinese word limit
- **WHEN** 候选为 24 个表意文字
- **THEN** 不被过滤；候选为 25 个表意文字时以 `too_many_words` 过滤

#### Scenario: Chinese sentence terminators
- **WHEN** 候选为「打开文件。然后保存」
- **THEN** 以 `multiple_sentences` 过滤；「打开文件，然后保存」不被过滤

### Requirement: Recap turn diagnostics

`recap` 在 assistant 轮次不足 `MIN_LLM_TURNS_FOR_RECAP` 时 SHALL 保持返回 `NoTurn`，并 SHALL 记录一条 debug 日志，带上会话 ID、统计到的轮次数与消息条数。

#### Scenario: Insufficient turns
- **WHEN** 会话消息里去重后的 assistant 回应少于 5 个
- **THEN** 返回 `NoTurn`，日志事件 `recap_insufficient_llm_turns` 带 `llm_turns` 与 `messages`

### Requirement: Auto compaction in-flight guard

自动压缩 SHALL 在压缩流程开始时登记在途标记，并保证无论流程正常结束还是 future 被丢弃，在途标记都被复位；会话已关闭时复位操作 SHALL 不重建该会话的状态。

#### Scenario: Flow dropped mid-way
- **WHEN** 压缩流程的 future 在登记结果之前被丢弃
- **THEN** 该会话的 `compacting` 复位为 `false`，下一轮可以再次触发自动压缩

#### Scenario: Session already closed
- **WHEN** 守卫释放时会话状态已被 `session.closed` 清理
- **THEN** 不重新创建该会话的状态

### Requirement: Summary model call observability

compact-llm SHALL 在每次摘要模型调用开始时记录 `compact_llm_model_call_started`（系统提示与转录的字符数），在收到首个分块时记录 debug 日志，在调用结束时记录 `compact_llm_model_call_finished` 或 `compact_llm_model_call_failed`（耗时、首块耗时、错误分类）。日志 SHALL 只含长度、耗时与分类，不含提示词、转录与模型回复正文。

#### Scenario: Call completes
- **WHEN** 摘要模型调用返回终态
- **THEN** 依次出现 `compact_llm_model_call_started` 与结束事件，两者带相同的 `session_id`
