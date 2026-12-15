## ADDED Requirements

### Requirement: 上下文超限的恢复不设次数上限

同一失败序列（两次成功模型请求之间的连续超限）内，每次上下文超限询问 SHALL 进入恢复，
MUST NOT 因次数达到上限而直接放弃。模型请求成功完成（`After(ModelRequest, Completed)`）、
运行结束（`LoopEnd`）或会话关闭后 SHALL 开始新的失败序列；单轮 `Finalized` MUST NOT 结束
失败序列。处理尚未返回时 MUST NOT 对同一会话重复进入。上下文侧 SHALL 只把错误原因
`ContextLimitExceeded` 视为超限；上游 413 是否归为这一类由模型侧决定。

#### Scenario: 连续超限持续恢复

- **WHEN** 同一运行内连续收到多次上下文超限询问，且会话仍有可落盘的工具结果或压缩仍能让会话变小
- **THEN** 每次询问都安排重试，直到无法再让会话变小

#### Scenario: 成功请求后重新获得完整恢复

- **WHEN** 重试的模型请求成功完成，运行继续执行后再次超限
- **THEN** 新的失败序列重新从落盘历史工具结果与 LLM 压缩开始恢复

#### Scenario: 单轮结束不结束失败序列

- **WHEN** 某次运行中一轮结束（`Finalized`）后，同一运行再次超限
- **THEN** 继续在原失败序列内恢复，已停滞的压缩不会被重复调用

#### Scenario: 在途处理阻止重复触发

- **WHEN** 前一次恢复尚未返回，同一会话再次收到询问
- **THEN** 不重复进入恢复

### Requirement: 先裁剪历史工具结果再压缩

超限恢复 SHALL 先把当前轮以前、尚未落盘的历史工具结果落盘为会话媒体（`to_media`），消息里
只保留预览与文件路径，MUST NOT 删除消息。落盘 SHALL 从旧到新进行，跳过已落盘的结果和落盘后
不会更短的过短结果；单条消息落盘失败时保留原文并继续处理其余消息。随后 SHALL 调用 LLM 压缩。

#### Scenario: 历史工具结果先落盘

- **WHEN** 当前轮以前有两条尚未落盘的长工具结果，随后压缩成功
- **THEN** 压缩请求发起时这两条结果已经带落盘预览，续推返回 `is_continue=true`、
  `reason=reactive_compact_retry`

#### Scenario: 媒体服务缺席

- **WHEN** 会话媒体服务不可用
- **THEN** 工具结果保持原文，恢复只依靠 LLM 压缩

### Requirement: 压缩只替换当前轮以前的内容

响应式压缩请求 SHALL 以最后一条用户消息（压缩摘要不算）为当前轮的起点，方向为 `UpTo`，
摘要 MUST NOT 替换当前轮里的任何消息。读不到用户消息时 MUST NOT 发起压缩。

#### Scenario: 重试请求保留用户当前提问

- **WHEN** 会话为 `[早前的提问, 早前的回答, 当前提问]` 并发生超限
- **THEN** 压缩请求的分界是当前提问；提交后从当前提问开始的消息与提交前完全一致

#### Scenario: 没有用户消息

- **WHEN** 会话里没有用户消息
- **THEN** 不发起压缩、不改会话

### Requirement: 每次重试之前会话必须确实变小

续推处理 SHALL 只在有工具结果落盘、或 LLM 压缩提交后会话规模变小时安排重试。会话规模按字典序
比较：先比压缩产物之外的真实消息数，再比压缩写入的摘要与边界数。压缩提交后没有让会话变小时
SHALL 记为停滞，本失败序列内 MUST NOT 再次调用压缩，但本次仍重试一次。持续超限时恢复 MUST
在有限步内结束，MUST NOT 出现会话不再变小却继续重试。

#### Scenario: 压缩让会话变小后重试

- **WHEN** LLM 压缩提交后会话规模小于提交前
- **THEN** 续推返回 `is_continue=true`、`reason=reactive_compact_retry`

#### Scenario: 压缩没有让会话变小时只再重试一次

- **WHEN** LLM 压缩提交后会话规模不小于提交前
- **THEN** 本次仍以 `reason=reactive_compact_retry` 重试，之后的询问不再调用压缩

### Requirement: 压缩失败或停滞时继续落盘工具结果

LLM 压缩失败（服务不可用、摘要失败、消息不足、解析不到模型）或已停滞时，SHALL 继续把当前轮
里较早的工具结果落盘，最近 2 组保持原文；有结果落盘时以 `reason=reactive_compact_fallback`
重试。LLM 压缩因用户取消或宿主 hook 拒绝而中止时 SHALL NOT 继续落盘当前轮，续推返回 `None`。

#### Scenario: 压缩失败后继续落盘当前轮里较早的结果

- **WHEN** 当前轮里有四组尚未落盘的长工具结果，压缩失败
- **THEN** 当前轮以前的两组与当前轮里较早的两组落盘，最近两组保持原文，续推返回
  `is_continue=true`、`reason=reactive_compact_fallback`

#### Scenario: 压缩被中止

- **WHEN** LLM 压缩因用户取消或宿主 hook 拒绝而中止
- **THEN** 当前轮里的工具结果保持原文，续推返回 `None`

### Requirement: 无法再变小时按原错误结束

没有可落盘的工具结果、LLM 压缩又失败或已停滞时，`compact-reactive` MUST NOT 修改会话，
续推 SHALL 返回 `None`，执行循环按原错误结束。

#### Scenario: 新会话的第一问就超限

- **WHEN** 会话只有当前提问、没有工具结果，LLM 压缩因消息不足失败
- **THEN** 不写会话，续推返回 `None`
