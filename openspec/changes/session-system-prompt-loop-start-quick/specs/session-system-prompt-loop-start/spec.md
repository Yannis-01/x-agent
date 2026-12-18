## Purpose

规定 `prompt_async` 请求里的 `system` / `append_system_prompt` 如何随输入进入 Runtime，以及 context 插件何时把它们写进会话上下文。

## ADDED Requirements

### Requirement: System prompt parameters travel in the instance extras

`session-controller` SHALL 把请求里的 `system` / `append_system_prompt` 以 `SystemPromptRequest` 写进 `AgentOptions::extras` 的 `codeagent.context.system-prompt-request.v1` 键下，随输入交给 Runtime；两项都没传时 SHALL NOT 写这个键，也 SHALL NOT 触碰会话上下文。`prompt_async` SHALL NOT 依赖会话上下文服务，参数存在与否都不影响受理结果。

#### Scenario: Both parameters given

- **WHEN** `prompt_async` 带 `system` 与 `append_system_prompt`
- **THEN** Runtime 收到的输入的实例配置扩展字段里，约定键下是 `{ "system": …, "append": … }`
- **AND** 响应为 202，不依赖上下文服务是否挂载

#### Scenario: Only the append parameter given

- **WHEN** `prompt_async` 只带 `append_system_prompt`
- **THEN** 约定键下只有 `append` 一项

#### Scenario: No parameters given

- **WHEN** `prompt_async` 不带这两个参数
- **THEN** 实例配置扩展字段里没有约定键

### Requirement: The context plugin writes the parameters at loop start

context 插件 SHALL 订阅 `agent-runtime/agent.loop_start`，从事件的 `agent_context.extras` 读回 `SystemPromptRequest`，并依次调用 `set_system_prompt`（`system` 存在时）与 `append_system_prompt`（`append` 存在时）写进该会话的上下文。写入 SHALL 在该 Run 的 Loop 启动之前完成（Runtime 并行分发等待订阅方）。没带约定键、或键下的值不是合法的 `SystemPromptRequest`、或两项都为空时 SHALL NOT 触碰会话上下文。写入失败 SHALL NOT 阻断 Loop，只记录一条固定文案的告警，日志里不含提示词正文。

#### Scenario: Both parameters carried by the instance

- **WHEN** 某次 Run 的 `agent.loop_start` 事件里，实例配置带 `{ "system": "CUSTOM", "append": "APPEND" }`
- **THEN** 该会话随后组装出的系统提示段依次是 `CUSTOM`、`APPEND`（替换取代基线，追加接在末尾）

#### Scenario: Only the append entry carried

- **WHEN** 实例配置只带 `{ "append": "APPEND" }`
- **THEN** 系统提示段是基线加 `APPEND`，替换项不被触碰

#### Scenario: No usable request

- **WHEN** 实例配置没有约定键，或键下的值不是合法请求
- **THEN** 会话的系统提示段保持基线

#### Scenario: Session not registered

- **WHEN** 事件对应的会话没有登记上下文
- **THEN** 写入失败只留痕，其他会话不受影响，分发正常完成
