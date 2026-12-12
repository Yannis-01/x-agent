## Purpose

规定 `session.get` 返回前提供给其他领域的 waterfall 挂载点。

## ADDED Requirements

### Requirement: The endpoint dispatches a pre-return waterfall

`session.get` SHALL 在返回前派发 `SessionInfoGetEvent`（事件名 `post/session/get`），载荷 SHALL 是即将返回的响应 JSON 本身，订阅方改写后的载荷 SHALL 成为最终响应。没有订阅方时 SHALL 原样返回；分发失败时 SHALL 记录告警并返回终端载荷，不让只读查询失败。

#### Scenario: Subscriber fills a field
- **WHEN** 订阅方在载荷里写入一个字段
- **THEN** HTTP 响应带上该字段，原有字段不变

#### Scenario: No subscriber
- **WHEN** 没有任何订阅方
- **THEN** 响应与未派发 waterfall 时一致

### Requirement: Session lookup errors are unchanged

会话不存在或 ID 形状非法时，端点 SHALL 分别返回 404 与 400，且 SHALL NOT 派发 waterfall。

#### Scenario: Unknown session
- **WHEN** 请求的会话不存在
- **THEN** 响应 404 且没有 waterfall 载荷
