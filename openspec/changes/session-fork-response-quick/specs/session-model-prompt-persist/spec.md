## ADDED Requirements

### Requirement: `prompt_async` 显式模型写回会话选模

`POST /api/v2/session/{session_id}/prompt_async` 的请求体带 `model` 且 Runtime 受理成功时，SHALL 在
返回受理回执之前把该模型写成该会话的选模（`model_selection/current_model` 事实），后续不带模型的
Turn、分叉与子会话 SHALL 按它解析模型。写回 SHALL NOT 改变本次 Run 使用的模型：本次 Run SHALL
继续按请求显式给出的模型执行。请求不带 `model` 时 SHALL NOT 写入会话选模。`agent` 定义补全的模型
SHALL NOT 写回。写回失败 SHALL NOT 回滚已受理的输入，回执状态码 SHALL 保持 202，并 SHALL 记录告警。

#### Scenario: 带模型发输入后会话选模生效
- **WHEN** 会话当前选模是默认 A，客户端带 `second/model-b` 发一次 `prompt_async`
- **THEN** 回执为 202；该会话的 `GET /session/{id}` 与 `metadata.current_model` 都是 `second/model-b`

#### Scenario: 分叉继承 prompt 写回的模型
- **WHEN** 会话按 `second/model-b` 发过输入并写回选模，随后被分叉
- **THEN** 分叉会话的选模是 `second/model-b`，分叉响应顶层 `model` 也是它

#### Scenario: 不带模型不写回
- **WHEN** `prompt_async` 的请求体没有 `model`
- **THEN** 不产生任何会话选模写入，会话保持原有选模

#### Scenario: 写回失败不影响受理
- **WHEN** 会话选模写入返回不可用
- **THEN** 回执仍为 202，本次 Run 仍按请求模型执行，并记录 `prompt_model_selection_not_persisted` 告警

#### Scenario: 定义里的模型不写回
- **WHEN** 请求显式给了 `model` 且 `agent` 定义也声明了模型
- **THEN** 本次 Run 用请求模型，写回的也是请求模型，而不是定义里的模型
