## ADDED Requirements

### Requirement: 模型服务请求尝试采集

inspector 启用时 SHALL 订阅模型服务的 `model-request/started`、`model-request/retried`、`model-request/failed` 与 `post/model-request` 事件，并为每次实际出站尝试保留一条记录：请求方法、路径、查询串、请求头、编码后的请求体，以及终态。对带决策的事件，inspector MUST 原样返回下游决策，MUST NOT 改写、中止或重试模型请求。事件没有携带的字段 MUST NOT 出现在记录中。

#### Scenario: 响应开始前失败

- **WHEN** 某次尝试以 HTTP 401 失败，模型服务发布 `model-request/failed`
- **THEN** network 页面出现一条状态为 `failed` 的尝试记录，带状态码 401、错误类别、错误码和上游错误正文，以及该次尝试实际发出的请求头与请求体

#### Scenario: 没有开始事件的失败

- **WHEN** inspector 收到 `model-request/failed` 而此前没有对应的 `model-request/started`
- **THEN** 仍然出现一条状态为 `failed` 的尝试记录，包含失败详情与请求体，不显示开始时间

#### Scenario: 成功

- **WHEN** 某次尝试成功，模型服务发布 `post/model-request`
- **THEN** 对应的尝试记录状态变为 `finished`，响应体给出停止原因与用量

#### Scenario: 重试

- **WHEN** 第一次尝试失败且下游订阅方要求重试，随后开始第二次尝试
- **THEN** 第一次尝试的记录标记为已被重试取代，第二次尝试是另一条独立记录，尝试序号为 2

#### Scenario: 标识缺失

- **WHEN** 事件载荷不带会话标识
- **THEN** 尝试记录不显示会话、运行或轮次标识

#### Scenario: 缓存容量

- **WHEN** 尝试记录与 Agent Runtime 记录合计超过 100 条
- **THEN** 淘汰最早的一条记录，不论类别
