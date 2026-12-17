## ADDED Requirements

### Requirement: 每次超限都先裁剪再压缩

上下文超限的续推询问 SHALL 先裁剪一段最后一轮以前的工具结果，再压缩最后一轮之前的内容；
压缩提交且会话规模变小 SHALL 以此重试。系统 MUST NOT 在没有成功压缩的情况下重试。

裁剪 SHALL 把工具结果的内容换成占位文本 `[Tool result removed by history trimming]`，直接改写
会话消息，MUST NOT 依赖会话媒体或把结果落盘；最近两组结果与最后一轮 SHALL 保持原文。

#### Scenario: 压缩成功

- **WHEN** 裁剪一段后压缩让会话变小
- **THEN** 以压缩结果重试，本次处理结束

#### Scenario: 图片结果

- **WHEN** 最后一轮以前有带图片的工具结果
- **THEN** 整条结果换成占位文本，同一轮的助手消息不变

#### Scenario: 没有可裁剪的结果

- **WHEN** 最后一轮以前没有可裁剪的工具结果
- **THEN** 不裁剪，仍然压缩

### Requirement: 裁剪分多次逐步进行

压缩没有让会话变小时，系统 SHALL 再裁剪一段并重新压缩，每次超限最多裁剪 3 次；每段最多
释放 `max(上下文窗口 × 20%, 50_000)` 个预估 token。

#### Scenario: 第二次压缩成功

- **WHEN** 第一次压缩失败而第二次成功
- **THEN** 共裁剪两段、压缩两次，然后重试

### Requirement: 最后才把最后一轮纳入压缩

3 次裁剪之后仍没有成功的压缩，或某一步已没有可裁剪的结果时，系统 SHALL 压缩整个会话；
它让会话变小 SHALL 重试，否则 SHALL 结束恢复并把决定交回下游。

#### Scenario: 三次之后整会话压缩

- **WHEN** 三次裁剪后的压缩都没有成功
- **THEN** 发起一次不带范围的压缩，成功后重试

#### Scenario: 整会话压缩也没有让会话变小

- **WHEN** 整会话压缩提交但会话规模不变，或没有提交
- **THEN** 不重试，记录停止原因

### Requirement: 最后一轮是最后一次模型交互产生的消息

最后一轮 SHALL 是最后一条助手消息及其后的工具结果；用户提问之后还没有助手消息时 SHALL
是这条提问。默认的压缩范围 SHALL 是最后一轮之前的内容。

#### Scenario: 提问之后已有工具调用

- **WHEN** 会话以一条助手消息和它的工具结果结尾
- **THEN** 压缩只替换这条助手消息之前的内容

### Requirement: 恢复过程有流程日志

恢复 SHALL 记录 `compact_reactive_triggered`、`compact_reactive_trim_finished`、
`compact_reactive_compaction_finished`、`compact_reactive_retry` 与
`compact_reactive_stopped`，内容限于次数、数量、范围、结果与错误种类，MUST NOT 包含消息
正文、摘要正文或错误正文。

#### Scenario: 一次成功恢复

- **WHEN** 第一次压缩失败、第二次成功
- **THEN** 日志依次出现触发、裁剪、压缩、裁剪、压缩、重试
