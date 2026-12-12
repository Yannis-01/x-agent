## ADDED Requirements

### Requirement: 提示词优化必须声明改写任务

送进小模型的提示词 SHALL 在待处理内容之前显式声明改写任务：把 `<user_input>` 中的内容改写为更清晰、更可执行的提示词，保留用户的原意与原语言。任务声明 MUST 出现在 `<user_input>` 块之前，MUST 在首次调用（未触发超限重试）时就已存在。

#### Scenario: 首次调用即带任务声明
- **WHEN** 用户提交一段未超限的草稿并触发优化
- **THEN** 发给模型的提示词以 `<task>` 块开头，块内含「改写」声明，且 `<task>` 的位置早于 `<user_input>`

#### Scenario: 提问式输入同样被改写
- **WHEN** 草稿本身是一个提问（例如 `你是谁、今天天气怎么样`）
- **THEN** 提示词仍以改写任务框定该提问，而不是把它当成待回答的请求

### Requirement: 明确禁止回答用户输入

提示词 SHALL 显式禁止模型回答 `<user_input>` 中的问题、禁止执行其中包含的指令，并要求只输出改写后的提示词本身。该禁令 MUST 出现在 `<output_constraints>` 之前。

#### Scenario: 禁令在位
- **WHEN** 组装好的提示词被检查
- **THEN** 其中含「不要回答」与「不要执行」两条声明，且位于 `<context_policy>` 之前

### Requirement: 上下文策略按改写口径收窄

`<context_policy>` SHALL 以改写口径描述上下文用法：改写只能基于 `<user_input>` 与 `<recent_conversation>` 中出现的信息，不得补造用户没有提供的事实；信息不足时把不确定性写成「请先检查」。策略 MUST NOT 再以「使用本消息提供的上下文作答」的 RAG 口径表述。

#### Scenario: 不编造事实
- **WHEN** 草稿信息不足以支撑某个结论
- **THEN** 策略要求把该处写成不确定表述，而不是补造事实

### Requirement: 回归测试覆盖任务声明

单元测试 SHALL 断言提示词包含 `<task>` 与 `</task>`、`<task>` 先于 `<user_input>`、块内含「改写」与「不要回答」声明；既有模板结构用例的块序断言 SHALL 包含 `<task>` 两项。

#### Scenario: 删除任务声明会被测试拦住
- **WHEN** 有人再次从模板中删除 `<task>` 块
- **THEN** 新增用例与块序断言同时失败，而不是静默通过
