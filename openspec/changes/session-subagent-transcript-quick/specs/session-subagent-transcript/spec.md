## ADDED Requirements

### Requirement: 会话的 parent_type 持久化

系统 SHALL 在会话的 init 条目中写入 `parentType` 字段，取值为 `"root"`（无父的普通会话）、`"fork_root"`（`fork_session` 派生、本身是主会话）或 `"parent"`（子代理会话）。本仓的会话条目与 init 投影 SHALL 携带 `parent_type: Option<ParentType>`（`None` = 旧数据未记录）；契约的 `SessionContext` 字段 SHALL 保持不变。`create_session` 带 `parent_session_id` 时 SHALL 记为 `Parent`，不带时 SHALL 记为 `Root`；`fork_session` 以 `ForkOptions.agent_id` 是否存在表达形态：给出记 `Parent`，缺省记 `ForkRoot`。

#### Scenario: 派发层创建子代理会话
- **WHEN** 以 `parent_session_id = Some(父会话)` 调用 `create_session`
- **THEN** 新会话的 init 条目含 `"parentType": "parent"`，本仓会话条目记录 `Some(Parent)`

#### Scenario: 用户直接创建会话
- **WHEN** 以 `parent_session_id = None` 调用 `create_session`
- **THEN** 新会话的 init 条目含 `"parentType": "root"`

#### Scenario: fork 出来的主会话
- **WHEN** 以 `ForkOptions { agent_id: None, .. }` 调用 `fork_session`
- **THEN** 新会话的 init 条目含 `"parentType": "fork_root"`，且其转录落在自己的主文件

#### Scenario: 继承型子代理分叉
- **WHEN** 以 `ForkOptions { agent_id: Some(..), .. }` 调用 `fork_session`
- **THEN** 新会话的 init 条目含 `"parentType": "parent"`

#### Scenario: 旧数据缺字段
- **WHEN** 读取没有 `parentType` 的 init 条目
- **THEN** `parent_type` 为 `None`，读路径按「自己的主文件」处理，不报错

### Requirement: 子代理会话的转录落点

子代理会话（`parent_type` 为 `parent`）的主转录 SHALL 落在 `{project_dir}/{parent_session_id}/subagents/agent-{session_id}.jsonl`；`root` 与 `fork_root` 会话的主转录 SHALL 落在 `{project_dir}/{session_id}.jsonl`。转录端口 SHALL 以 `create_transcripts(session_id, working_directory, parent_session_id: Option<SessionId>)` 表达落点：`None` 落自己的主文件，`Some(parent)` 落父会话目录的 `subagents/`，其项目目录由父会话既有转录所在的项目目录推导。该参数是对既有入口的签名变更，消费方 SHALL 同批适配。

#### Scenario: 子代理会话不进入父会话主视图
- **WHEN** 子代理会话写入消息
- **THEN** 消息只出现在 `{parent}/subagents/agent-{child}.jsonl`，父会话 `{parent}.jsonl` 的行数不变

#### Scenario: 子代理会话可以派发下一层
- **WHEN** 子代理会话自身派发子代理
- **THEN** 孙会话转录落在 `{project_dir}/{child}/subagents/agent-{grandchild}.jsonl`

### Requirement: 按会话 ID 的两级定位

系统 SHALL 在会话未登记时按「`{project_dir}/{session_id}.jsonl`」→「`projects/*/*/subagents/agent-{session_id}.jsonl`」两级精确探测定位其转录，文件名 SHALL 与会话 ID 精确相等；定位 SHALL NOT 把同一 `subagents/` 目录下属于其它会话的文件当成该会话的转录。

#### Scenario: 重启后恢复子代理会话
- **WHEN** 磁盘上只有 `{parent}/subagents/agent-{child}.jsonl`，没有 `{child}.jsonl`
- **THEN** `open_session(child)` 成功并读到子会话历史

#### Scenario: 同一目录下的兄弟文件不串味
- **WHEN** `{parent}/subagents/` 下同时存在 `agent-{parent}.jsonl` 与 `agent-{grandchild}.jsonl`
- **THEN** 打开 `grandchild` 只读到 `agent-{grandchild}.jsonl` 的记录

#### Scenario: 旧 fork 形态仍可解析
- **WHEN** 磁盘上是旧形态 `{target}/subagents/agent-{agent_id}.jsonl`
- **THEN** `open_session(target)` 仍能定位到该文件

### Requirement: 子代理会话的删除语义

删除子代理会话 SHALL 移除其转录文件与自己的会话目录；删除父会话 SHALL 连同其 `subagents/` 下的子代理转录一并移除。

#### Scenario: 删除子代理会话
- **WHEN** 删除 `child`
- **THEN** `{parent}/subagents/agent-{child}.jsonl` 与 `{project}/{child}` 目录都不存在，`{parent}.jsonl` 保留

#### Scenario: 删除父会话
- **WHEN** 删除 `parent`
- **THEN** `{project}/{parent}` 整体消失，其 `subagents/` 下的子代理转录一并删除

### Requirement: 会话枚举包含子代理会话

`list_session_ids` SHALL 从项目目录一级（`{sid}.jsonl` 文件名、`{sid}/` 目录名）与两级（`{parent}/subagents/agent-{sid}.jsonl` 文件名）收集会话 ID，去重后按字母序返回。会话列表（`list_transcripts`）SHALL 只扫项目目录一级的主文件，因此子代理会话不出现在会话列表里。

#### Scenario: 列表同时含父子
- **WHEN** 存在父会话与两层子代理会话
- **THEN** 返回的 ID 集合同时包含父、子、孙，且无重复

#### Scenario: 会话列表不含子代理
- **WHEN** 子代理会话只以 `{parent}/subagents/agent-{sid}.jsonl` 存在
- **THEN** 会话列表（`list_transcripts`）不包含该子会话
