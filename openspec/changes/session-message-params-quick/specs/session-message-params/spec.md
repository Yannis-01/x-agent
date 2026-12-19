## ADDED Requirements

### Requirement: `session.messages` 查询参数全部生效

`GET /session/{sessionID}/message` SHALL 接受并兑现契约 `SessionMessagesQuery` 声明的全部查询参数：
`directory`、`workspace`、`limit`、`before`、`after`、`around`、`role`、`skipGlobalScan`、
`expandSubagent`、`parentSessionId`。未给出的参数 SHALL NOT 改变既有响应（消息合并、工具结果合并、
`is_mute` 过滤、pre-compact 展示与恒为 `null` 的游标两端）。参数非法 SHALL 返回 `400`，错误码
`session.invalid_request`。

#### Scenario: 不传参数的响应保持不变
- **WHEN** 请求 `GET /session/{id}/message`，不带任何查询参数
- **THEN** 返回全部消息，`cursor.previous` 与 `cursor.next` 均为 `null`

#### Scenario: 非法参数被拒绝
- **WHEN** 请求 `limit=-1`、`limit=9007199254740992`、`limit=abc` 或 `role=assistant`
- **THEN** 返回 `400`，错误码 `session.invalid_request`

### Requirement: 会话归属断言

`GET /session/{sessionID}/message` SHALL 把 `directory` 与 `workspace` 作为会话归属断言：二者同时
给出 SHALL 返回 400；`workspace` 非空白且等于会话记录的工作区标识，否则 400；`directory` 为绝对
路径且等于会话当前工作目录或其规范路径，否则 400。断言 SHALL NOT 把请求重定向到另一会话或任意
本机路径。会话不存在 SHALL 仍返回 404。

#### Scenario: 归属匹配通过
- **WHEN** 请求带 `directory=<会话当前目录>` 或 `workspace=<会话工作区标识>`，与会话记录一致
- **THEN** 返回 `200` 与正常消息列表

#### Scenario: 归属不匹配拒绝
- **WHEN** 请求带不匹配的 `directory`、相对目录、不匹配的 `workspace`，或同时带 `directory` 与
  `workspace`
- **THEN** 返回 `400`，错误码 `session.invalid_request`

### Requirement: 按消息 ID 游标分页

`GET /session/{sessionID}/message` SHALL 用 `limit` 与 `before`/`after`/`around` 对最终消息列表
分页：`limit` 为非负整数（不超过 `9007199254740991`）；`before`/`after` 是开区间边界，分别取边界
之前/之后的消息；`around` 以指定消息为锚点取包含锚点的窗口；`before`/`after`/`around` 互斥；
游标 ID 必须存在于当前过滤后的消息列表，否则 400。无游标且给出 `limit` SHALL 返回列表末尾最新一页；
`limit=0` SHALL 返回空列表与 `null` 游标。`cursor.previous` SHALL 为当前结果集首条消息 ID（前面
仍有消息时）或 `null`，`cursor.next` SHALL 为当前结果集末条消息 ID（后面仍有消息时）或 `null`；
把非空的 `previous` 传给 `before`、把非空的 `next` 传给 `after` SHALL 返回非空数据。

#### Scenario: 最新一页与向前翻页
- **WHEN** 会话有 6 条消息 `m1..m6`，依次请求 `limit=2` 与 `before=<首屏 previous>&limit=2`
- **THEN** 首屏为 `m5,m6` 且 `next=null`、`previous` 非空；上一页为 `m3,m4`，两页无重叠

#### Scenario: 向后翻页
- **WHEN** 请求 `after=m3&limit=2`
- **THEN** 返回 `m4,m5`，`previous` 与 `next` 非空

#### Scenario: 锚点窗口
- **WHEN** 请求 `around=m3&limit=3`
- **THEN** 返回包含 `m3` 的 3 条消息，两侧尽量均衡

#### Scenario: 互斥与未知游标
- **WHEN** 请求 `before=m2&after=m4` 或 `before=ghost`
- **THEN** 返回 `400`，错误码 `session.invalid_request`

### Requirement: 角色过滤

`GET /session/{sessionID}/message` SHALL 接受 `role=user` 与 `role=all`：`user` 只返回投影后
`info.role == "user"` 的消息，`all` 或缺省返回全部；过滤 SHALL 发生在分页与游标解析之前，游标 SHALL
在过滤后的列表中解析。

#### Scenario: 只返回用户侧消息
- **WHEN** 会话有用户与助手交替消息，请求 `role=user`
- **THEN** 响应中每条消息的 `info.role` 都是 `user`；`role=all` 时两者都返回

### Requirement: 跳过未登记会话的全局扫描

`GET /session/{sessionID}/message` SHALL 在 `skipGlobalScan=true` 时不通过全局转录扫描恢复未登记
会话：未登记且无 `parentSessionId` SHALL 返回 404；未登记且带 `parentSessionId` SHALL 按父会话
目录精确打开；已登记会话 SHALL 照常返回消息。

#### Scenario: 跳过全局扫描
- **WHEN** 会话未登记但磁盘有转录，请求带 `skipGlobalScan=true` 且无 `parentSessionId`
- **THEN** 返回 `404`；不带该参数时恢复会话并返回 `200`

#### Scenario: 父会话断言仍可精确定位
- **WHEN** 子代理会话未登记，请求带 `parentSessionId=<父会话>` 与 `skipGlobalScan=true`
- **THEN** 按父会话目录定位并返回 `200`

### Requirement: 展开子代理会话消息

`GET /session/{sessionID}/message` SHALL 在 `expandSubagent=true` 时把目标会话的全部下级子代理会话
（递归）消息并入响应：每个会话内部独立合并消息与归属父消息，合并列表按消息创建时间稳定排序；每条
消息的 `info.sessionID` SHALL 保持其所属会话；分页、角色过滤与游标 SHALL 作用在合并后的列表上。
`expandSubagent=false` 或缺省 SHALL 只返回目标会话消息。

#### Scenario: 展开父子会话消息
- **WHEN** 父会话与子代理会话各有消息，分别请求 `expandSubagent=true` 与 `false`
- **THEN** `true` 同时包含两侧消息且 `info.sessionID` 各自正确；`false` 只包含父会话消息
