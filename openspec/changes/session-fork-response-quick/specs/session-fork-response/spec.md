## ADDED Requirements

### Requirement: 分叉端点的响应使用会话查询的投影链路

`POST /api/v1|v2/session/{session_id}/fork` 的 2xx 响应 SHALL 先按会话查询端点同一套
`session_json` 投影，再派发 `post/session/get` waterfall（`SessionInfoGetEvent`），与
`GET /api/v1|v2/session/{session_id}` 使用同一条字段补齐链路。waterfall 分发失败 SHALL 记录告警并
返回未经补齐的投影，分叉结果 SHALL NOT 因此失败。

#### Scenario: 分叉响应带领域补齐的字段
- **WHEN** 一个 `post/session/get` 订阅方在会话对象上补齐字段 `X`，然后对一个有对话的会话发起分叉
- **THEN** 分叉响应包含该订阅方补齐的 `X`，取值与对分叉出来的会话执行 `GET /session/{id}` 一致

#### Scenario: 分叉响应带继承来的选模
- **WHEN** 来源会话已显式选择模型 M（`model_selection/current_model` 事实在锚点之前），并以不给出锚点的方式分叉
- **THEN** 分叉响应顶层 `model` 等于 M，且 `metadata.current_model` 也是 M

#### Scenario: 按锚点分叉取锚点处的选模
- **WHEN** 来源会话先选模型 A 并记录消息，再切到模型 B，然后以 A 之后、B 之前的消息为锚点分叉
- **THEN** 分叉响应顶层 `model` 等于锚点处生效的选模，而不是来源会话最新的选模

#### Scenario: 没有订阅方时响应不新增字段
- **WHEN** 进程内没有任何 `post/session/get` 订阅方，对会话发起分叉
- **THEN** 分叉响应与会话查询端点一样只包含 `session_json` 的字段，不出现补齐字段

#### Scenario: waterfall 分发失败不阻塞分叉
- **WHEN** 一个 `post/session/get` 订阅方在分叉响应上分发时报错
- **THEN** 分叉端点在记录告警后返回未补齐的会话对象，状态码仍为 200，会话已经按分叉结果登记
