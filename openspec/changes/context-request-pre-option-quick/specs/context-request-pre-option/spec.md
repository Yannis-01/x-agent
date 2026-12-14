## Purpose

规定 `get_request_context` 的 `pre/context` 前置语义，以及仅对当次请求生效的 `RequestContextOption` 覆盖行为。

## ADDED Requirements

### Requirement: pre/context is dispatched with assembly inputs

`ContextContextApi::get_request_context` SHALL 在组装系统提示、消息与工具清单之前派发 `pre/context`（`ContextPreContextEvent`）。载荷 SHALL 包含 `session_id`、`revision`、`model`、`query_source`、装配前读取的原始会话消息 `messages` 与工具清单 `tools`。订阅方对 `model`、`query_source`、`messages`、`tools` 的改写 SHALL 作为本次装配的输入；`session_id` 与 `revision` SHALL 只读，改写不影响结果。

#### Scenario: Mapper rewrites tools
- **WHEN** 订阅方在 `pre/context` 的 mapper 中从载荷 `tools` 删掉某个工具
- **THEN** 本次请求的 `tools` 不含该工具，且系统提示按删减后的工具清单生成

#### Scenario: Mapper rewrites messages
- **WHEN** 订阅方在 `pre/context` 的 mapper 中向载荷 `messages` 追加一条会话消息
- **THEN** 本次请求的 `messages` 在对应位置包含该消息

#### Scenario: Retarget is ignored
- **WHEN** 订阅方改写载荷的 `session_id` 或 `revision`
- **THEN** 本次请求仍按调用方传入的 `session_id` 与已解析修订组装

### Requirement: pre/context can short-circuit or fail open

`pre/context` 的决策 SHALL 为 `Continue(PreContextPayload)` 或 `Return(RequestContext)`。`Return` SHALL 立即以该上下文作为 `get_request_context` 的结果返回，不再应用 `RequestContextOption`，也不再派发 `post/context`。没有订阅方、订阅方不返回决策或分发失败时，SHALL 使用原始输入继续默认装配；分发失败 SHALL 记录告警。

#### Scenario: Return short-circuits
- **WHEN** 订阅方在 `pre/context` 返回 `Return(context)`
- **THEN** `get_request_context` 返回该 `context`，且 `post/context` 订阅方未被调用

#### Scenario: Fail open on dispatch error
- **WHEN** `pre/context` 分发返回错误
- **THEN** 请求按默认输入组装，并记录一次告警

### Requirement: get_request_context accepts a per-request option

`ContextContextApi::get_request_context` SHALL 接受 `option: Option<RequestContextOption>`。`RequestContextOption` SHALL 包含 `system_override`、`system_append`、`tools_override`、`tools_append`、`message_override`、`message_append`。工具覆盖 SHALL 在系统提示生成之前生效；系统与消息覆盖 SHALL 分别在系统提示与消息转换完成后生效。所有覆盖 SHALL 只影响当次请求，不登记、不落盘。

#### Scenario: System override and append
- **WHEN** `system_override` 给出一段、`system_append` 给出一段
- **THEN** 请求的 `system` 只含这两段，且 override 在前、append 在后

#### Scenario: Tools override and append
- **WHEN** `tools_override` 给出空列表、`tools_append` 给出一个工具
- **THEN** 请求的 `tools` 只含 append 的工具，系统提示按该工具清单生成

#### Scenario: Messages override and append
- **WHEN** `message_override` 给出消息列表、`message_append` 给出另一条
- **THEN** 请求的 `messages` 先被 override 整体替换，再追加 append 的消息

#### Scenario: Option is not persisted
- **WHEN** 第一次调用带 `system_override`，第二次对同一会话不带 `option` 调用
- **THEN** 第二次结果与从未提供 option 的默认组装一致

### Requirement: option applies after pre and before post

`RequestContextOption` SHALL 在 `pre/context` 之后、`post/context` 之前应用。`post/context` 的 `Final` 覆盖项 SHALL 仍可覆盖 option 的结果。

#### Scenario: Post final wins over option
- **WHEN** option 覆盖了系统提示，且 `post/context` 以 `Final` 再覆盖系统提示
- **THEN** 最终系统提示为 `post/context` 给出的内容
