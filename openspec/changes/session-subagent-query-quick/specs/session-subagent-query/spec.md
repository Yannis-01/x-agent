## ADDED Requirements

### Requirement: 按父会话查询子代理会话详情

`GET /session/{sessionID}` SHALL 接受可选查询参数 `parentSessionId`。给出时该请求 SHALL 被视为
「按父会话查询子代理会话」：只在 `{父会话主转录所在项目目录}/{parentSessionId}/subagents/agent-{sessionID}.jsonl`
定位，SHALL NOT 回落到全项目目录扫描。父子关系 SHALL 由落点直接给出，SHALL NOT 需要读取转录 init
条目再校验。文件不存在时 SHALL 返回 `404`；`parentSessionId` 或会话 ID 不是 UUID 形状时 SHALL 返回
`400`。未给出该参数时行为 SHALL 与变更前一致。

#### Scenario: 命中父会话下的子代理会话
- **WHEN** 以 `GET /session/{child}?parentSessionId={parent}` 查询一个转录在 `{parent}/subagents/` 下的会话
- **THEN** 返回 `200`，`parentID` 为 `{parent}`，`parentType` 为 `"parent"`

#### Scenario: 父会话不匹配
- **WHEN** `{child}` 的转录实际在 `{parent}/subagents/` 下，而请求给出 `parentSessionId={other}`
- **THEN** 返回 `404`（不返回任何会话数据）

#### Scenario: 子代理转录不存在
- **WHEN** `GET /session/{unknown}?parentSessionId={parent}`，且 `{parent}` 目录下没有
  `agent-{unknown}.jsonl`
- **THEN** 返回 `404`

#### Scenario: 父会话 ID 形状非法
- **WHEN** `GET /session/{child}?parentSessionId=not-a-uuid`
- **THEN** 返回 `400`，错误码为 `session.invalid_request`

### Requirement: 会话列表可选择列出子代理会话

`GET /session` SHALL 接受可选查询参数 `withSubSession`（布尔，缺省 `false`）。为 `true` 时列表
SHALL 额外包含 `projects/*/*/subagents/agent-*.jsonl` 下的会话，父会话 ID SHALL 取自会话目录名，
并与主会话一起应用既有的 scope / directory / search / 归档 / 时间窗 / workspace 过滤，合并后统一
排序与分页。为 `false` 或缺省时列表内容 SHALL 与变更前完全一致。

文件名主干不是 UUID 形状的文件（如 `agent-not-a-session.jsonl`）SHALL 被跳过；`agent-*.meta.json`
等非转录文件 SHALL 不作为会话列出。

#### Scenario: 默认不列子代理会话
- **WHEN** `GET /session`（不带 `withSubSession`）且磁盘上存在子代理会话
- **THEN** 列表不包含它，父会话正常出现

#### Scenario: 显式列出子代理会话
- **WHEN** `GET /session?withSubSession=true`
- **THEN** 列表同时包含父会话与子代理会话，子会话项带 `parentID` 与 `parentType == "parent"`

#### Scenario: 子代理会话同样受过滤条件约束
- **WHEN** `GET /session?withSubSession=true` 且请求带 `search` / 时间窗 / `directory`
- **THEN** 子代理会话按与主会话相同的规则参与过滤

### Requirement: 会话响应标识父子关系形态

会话响应对象 SHALL 可选携带 `parentType`。转录落在父会话目录的 `subagents/` 下时 SHALL 为
`"parent"`；其余情况 SHALL 省略该键（不输出 `null`，也不猜测 `root` / `fork_root`——那需要 init
条目里的形态记录，本变更不引入对该数据的依赖）。

#### Scenario: 子代理会话
- **WHEN** 查询任意转录位于 `{父}/subagents/` 下的会话（带或不带 `parentSessionId`）
- **THEN** `parentType` 为 `"parent"`

#### Scenario: 主转录会话
- **WHEN** 查询一个主转录在项目目录下的会话
- **THEN** 响应省略 `parentType` 键，其余字段照常返回

### Requirement: 契约扩展不破坏既有实现

`SessionApi` 的按父查询与 `TranscriptApi` 的子代理会话摘要 SHALL 以「新增带缺省实现的方法」提供：
缺省 `get_sub_session` 退化为 `get_session`，缺省 `list_sub_transcripts` 返回空列表。既有实现、
既有调用点与既有方法签名 SHALL 保持不变。

#### Scenario: 未实现新方法的后端
- **WHEN** 某 `TranscriptApi` 实现不覆盖 `list_sub_transcripts`
- **THEN** 列表接口在 `withSubSession=true` 时返回的结果与 `false` 相同，不报错
