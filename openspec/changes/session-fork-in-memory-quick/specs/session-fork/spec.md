## ADDED Requirements

### Requirement: 分叉可以只存在于内存

`fork_session` SHALL 接受 `ForkOptions::disable_persistence`：为真时新会话 SHALL NOT 创建转录文件、SHALL NOT 写 init 条目，会话关闭即消失、不可恢复、不可导出；为假或缺省时 SHALL 保持既有落盘行为。`ForkOutcome.path` SHALL 在不落盘时为 `None`。

#### Scenario: 不写任何转录
- **WHEN** 对已有会话以 `disable_persistence = true` 分叉
- **THEN** 项目目录下既没有新会话的主转录文件，也没有它的数据目录，源会话转录逐字不变

#### Scenario: 新会话立即可用
- **WHEN** 不落盘分叉返回新会话标识
- **THEN** 读取该会话的消息视图得到源会话在同一锚点下的可达消息，且能继续追加消息

#### Scenario: 关闭即消失
- **WHEN** 关闭一个不落盘分叉出来的会话
- **THEN** 再次按 ID 查询该会话返回未找到，磁盘上没有任何可恢复的痕迹

### Requirement: 不落盘分叉的形态约束

不落盘分叉 SHALL 只复制模型视图（压缩后的可达消息）：`full` 对它 SHALL NOT 生效；`Branch` 形态 SHALL 以 `InvalidInput` 拒绝，不得静默降级为 clone。锚点截断规则 SHALL 与 clone 一致（含锚点本身）。

#### Scenario: 拒绝分支形态
- **WHEN** 以 `mode = Branch` 且 `disable_persistence = true` 请求分叉
- **THEN** 返回入参错误，且没有新会话被登记

#### Scenario: 锚点截断
- **WHEN** 以某条消息为锚点且 `disable_persistence = true` 请求分叉
- **THEN** 新会话的消息视图恰好是源会话到该消息（含）为止的可达消息

### Requirement: 不落盘分叉的父子关系

不落盘分叉出来的会话 SHALL 在注册表里保留父会话标识与父子形态：以 `agent_id` 请求（子代理形态）时，关闭父会话 SHALL 连带关闭它；不带 `agent_id` 时 SHALL 作为独立会话，不随父会话关闭。它 SHALL NOT 出现在会话列表与转录摘要里（没有转录可扫描）。

#### Scenario: 子代理形态随父关闭
- **WHEN** 以 `agent_id` 且 `disable_persistence = true` 分叉，然后关闭父会话
- **THEN** 该内存子会话也被移除，再查为未找到

### Requirement: 所有创建会话的接口都可以请求纯内存会话

`POST /session`、`POST /session/{id}/fork`、旧端口 `SessionForkApi::fork_session` 与扩展 sidecar SDK 的 `create` / `session.fork` SHALL 接受可选的「不落盘」请求字段（HTTP 为 `disablePersistence`），缺省为假以保持既有行为；请求为真时 SHALL 创建只存在于内存的会话。

#### Scenario: 创建接口的缺省行为不变
- **WHEN** 调用上述任一接口且不提供该字段
- **THEN** 会话照常落盘，行为与变更前一致

#### Scenario: 接口请求纯内存会话
- **WHEN** 调用上述任一接口并提供「不落盘」为真
- **THEN** 得到的会话只存在于内存，关闭后不可恢复
