## ADDED Requirements

### Requirement: 按父会话精确打开子代理会话

`SessionApi::open_session` SHALL 接受可选的父会话断言 `parent_session_id`。给出时，系统 SHALL
只在 `{父会话主转录所在项目目录}/{parent_session_id}/subagents/agent-{session_id}.jsonl` 定位该会话的
转录，SHALL NOT 回落到按会话 ID 的全局扫描；父会话不对应、文件不存在或不属于该父会话时 SHALL 返回
`NotFound`。未给出时行为 SHALL 与变更前一致（`{project_dir}/{session_id}.jsonl` → 全局扫描
`projects/*/*/subagents/agent-{session_id}.jsonl`）。已登记的会话重复打开时 SHALL 幂等返回其句柄，
SHALL 忽略父会话断言与 `cwd` 覆写。

#### Scenario: 重启后按父会话打开子代理会话
- **WHEN** 磁盘上只有 `{parent}/subagents/agent-{child}.jsonl`，以 `parent_session_id = Some(parent)` 调用
  `open_session(child)`
- **THEN** 打开成功，句柄的 `parent_session_id` 为 `Some(parent)`，读到子会话历史

#### Scenario: 父会话不匹配
- **WHEN** `child` 的转录实际挂在 `{parent}/subagents/` 下，而调用方给出 `parent_session_id = Some(other)`
- **THEN** 返回 `NotFound`，不返回任何会话数据、不登记注册表

#### Scenario: 子代理转录不存在
- **WHEN** 以 `parent_session_id = Some(parent)` 打开一个该父会话目录下没有 `agent-{session_id}.jsonl` 的会话
- **THEN** 返回 `NotFound`

#### Scenario: 不给断言时行为不变
- **WHEN** 以 `parent_session_id = None` 打开一个转录落在 `projects/*/*/subagents/` 下的会话
- **THEN** 按会话 ID 的两级定位打开成功（既有行为）

#### Scenario: 已登记会话幂等
- **WHEN** 对已登记的会话以任意 `parent_session_id` 再次调用 `open_session`
- **THEN** 直接返回既有句柄，不重发事件、不重新定位

### Requirement: 消息端点接受父会话断言

`GET /session/{sessionID}/message` SHALL 接受可选查询参数 `parentSessionId`。给出时该请求 SHALL
按「该父会话下的子代理会话」打开会话，父会话不对应或转录不存在时 SHALL 返回 `404`；参数不是 UUID
形状时 SHALL 返回 `400`（错误码 `session.invalid_request`）。未给出时行为 SHALL 与变更前一致。

#### Scenario: 命中父会话下的子代理会话
- **WHEN** 以 `GET /session/{child}/message?parentSessionId={parent}` 读取一个转录在 `{parent}/subagents/`
  下的会话
- **THEN** 返回 `200` 与该会话的消息

#### Scenario: 父会话不匹配
- **WHEN** 请求给出 `parentSessionId={other}`，而 `{child}` 的转录实际挂在 `{parent}/subagents/` 下
- **THEN** 返回 `404`
