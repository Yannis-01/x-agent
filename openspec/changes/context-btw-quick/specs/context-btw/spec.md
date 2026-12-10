## ADDED Requirements

### Requirement: 单轮无工具旁路提问

系统 SHALL 提供 `context-btw` 的旁路提问能力：基于给定请求快照回答一次提问，返回回答文本与本次用量。旁路请求 MUST NOT 携带任何工具定义，MUST NOT 执行工具，MUST 只发生一次模型往返；模型产出工具调用块时 SHALL 不执行该工具，而是返回要求用户改述的提示文本。空问题 MUST 不发起模型调用，按「无回复」返回。

#### Scenario: 正常回答
- **WHEN** 会话上下文可用、模型服务已发布，用户就当前对话提出一个问题
- **THEN** 返回纯文本回答与本次输入的 token 用量，且请求里没有任何工具定义

#### Scenario: 模型尝试调工具
- **WHEN** 模型返回的终态内容只含工具调用块而没有文本
- **THEN** 工具不被执行，回复文本说明模型试图调用该工具并提示改述

#### Scenario: 模型服务缺席
- **WHEN** 运行代次里没有模型服务
- **THEN** 按「无回复」返回，不 panic、不影响主对话

### Requirement: 复用主对话请求前缀

旁路请求 SHALL 以调用方给出的请求快照（系统提示段、有效消息、模型）为前缀发出，MUST 保持与主循环相同的段序与缓存标记；旁路 MUST NOT 写主对话转录、MUST NOT 写共享缓存后缀。末尾进行中的 assistant 消息 MUST 在发出前被剥离。

#### Scenario: 前缀一致
- **WHEN** 请求快照含两段系统提示（带缓存标记）与三条历史消息
- **THEN** 发出的请求系统段与消息序与快照逐项一致，仅追加一条包裹了双锚定指令的旁路提问

#### Scenario: 剥离进行中消息
- **WHEN** 快照末尾是一条只有思考块、没有正文的 assistant 消息
- **THEN** 该消息不进入旁路请求，其余前缀不变

### Requirement: 旁路提问端点

系统 SHALL 注册 `POST /api/v2/session/{sessionID}/side-question`，请求体为 `{question}`，响应为契约 `SideQuestionResponse`。业务终态（有回答、API 失败、无回复）SHALL 一律 200 并以 `result` 判别；会话 ID 形状非法 SHALL 400；会话未登记 SHALL 404。

#### Scenario: 有回答
- **WHEN** 对已登记会话提交合法问题且模型给出文本
- **THEN** 200，`result=ok`，`response` 为文本，`usage` 带四项用量

#### Scenario: 无回复
- **WHEN** 模型没有产出任何可用文本
- **THEN** 200，`result=no-response`，`response` 省略

#### Scenario: 非法或未登记
- **WHEN** 路径会话 ID 不是 UUID 形状，或该会话未在上下文服务登记
- **THEN** 分别返回 400 与 404 的 `ApiError` 信封，不发起模型调用

### Requirement: 装配与退役

bootstrap SHALL 在模型运行时与会话服务发布之后挂载 `context-btw` 服务，并在退役时先于会话服务与模型目录撤下。缺少模型或 HTTP 服务 SHALL 只降级对应能力，插件仍激活并发布服务。

#### Scenario: 挂载后可解析
- **WHEN** bootstrap 完成 context 侧服务挂载
- **THEN** `codeagent.context.btw` 可解析，HTTP 服务在场时其端点已注册

#### Scenario: 缺 HTTP 服务
- **WHEN** 运行代次里没有 HTTP 服务
- **THEN** 服务照常发布，但不注册端点；其余能力不受影响
