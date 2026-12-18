## Purpose

为真实工具审批提供模型生成的风险解释，使现有 Server HTTP 接口能返回可展示的解释正文和风险等级，并在配置、服务、模型或回复不可用时返回可区分且不泄露敏感内容的失败结果。生成解释不得代表批准或执行工具。

## ADDED Requirements

### Requirement: Explain a live tool approval through Server

系统 SHALL 对已开启解释功能且仍可查询的工具审批调用已配置的默认模型，返回 HTTP 200、`success=true` 和 `explanation.text/risk/riskDesc`；生成解释 SHALL 不修改审批决策、不执行被审批工具。

#### Scenario: Return a normal explanation
- **WHEN** 客户端使用有效凭据和真实待审批工具请求 ID 调用 v2 解释接口，功能已开启且模型返回符合约定的 JSON
- **THEN** 返回模型解释正文、风险说明和 `LOW`、`MEDIUM`、`HIGH` 中对应的风险等级，不带 `error`，同一审批仍处于 Pending，工具执行次数为 0

### Requirement: Resolve model services through declared dependencies

系统 SHALL 使用声明过模型服务依赖的独立解释组件调用模型；解释组件 SHALL 不拥有审批存储或审批关闭逻辑，模型服务的出现、撤回及解释组件的重建 SHALL 不由该组件取消或重建审批请求。

#### Scenario: Model becomes available after explanation component starts
- **WHEN** 配置与审批服务已就绪，模型服务尚未提供时存在一个待审批请求，之后发布模型服务并让解释组件就绪
- **THEN** 发布前解释返回模型不可用，发布后同一个请求 ID 能正常返回解释，审批 ID 与 Pending 状态不变

#### Scenario: Explanation component is rebuilt
- **WHEN** 存在待审批请求，解释组件因其模型依赖变更被重建
- **THEN** 重建后的解释服务可以查询原请求，解释组件自身不发出批准、拒绝、取消或超时事件，工具执行次数为 0

### Requirement: Distinguish explanation failures

系统 SHALL 保留 `success/explanation/error` 响应结构。已发布解释服务的业务失败 SHALL 返回 HTTP 200、`success=false`、无 `explanation`，`error` 使用固定的 `permission.explain.<reason>` 字符串；不得返回原始模型响应、工具入参、密钥、HTTP 正文或本机绝对路径。解释服务未发布 SHALL 继续返回 HTTP 503。

#### Scenario: Feature is disabled
- **WHEN** 顶层 `permissionExplainerEnabled` 显式为 false
- **THEN** 返回 `permission.explain.disabled`，模型出站次数为 0

#### Scenario: Feature is enabled by default
- **WHEN** 顶层 `permissionExplainerEnabled` 缺失、为 null 或不是布尔值
- **THEN** 解释功能保持开启，按请求查询和模型可用性继续，不返回 `permission.explain.disabled`

#### Scenario: Settings cannot be read
- **WHEN** 解释服务存在，但配置读取失败
- **THEN** 返回 `permission.explain.settings_unavailable`，不得伪装成功读取到了关闭开关

#### Scenario: Approval does not exist
- **WHEN** 功能已开启，但指定请求 ID 不存在
- **THEN** 返回 `permission.explain.request_not_found`，模型出站次数为 0

#### Scenario: Model preparation or lookup fails
- **WHEN** 模型服务缺失、无法绑定默认模型或无法准备模型请求
- **THEN** 返回 `permission.explain.model_unavailable`，不得声称请求不存在或开关关闭

#### Scenario: Model call fails
- **WHEN** 模型已准备完成，但模型调用返回错误
- **THEN** 返回 `permission.explain.model_failed`，错误原文中的令牌、提示词、路径或响应正文不进入 HTTP 返回或日志

#### Scenario: Model reply is invalid
- **WHEN** 模型返回空文本、非 JSON、缺少解释正文、空白解释正文或集合外风险等级
- **THEN** 返回 `permission.explain.invalid_response`，不把原始回复作为解释展示

### Requirement: Use a bounded auxiliary call for explanation

解释调用 SHALL 使用辅助调用策略，默认最长等待 480 秒；auto 分类器通过模型运行时调用时 SHALL 保留自身的 8 秒策略。解释 SHALL 通过对话运行时入口调用配置里的默认模型并受该截止时间约束，超时不得批准或执行工具。

#### Scenario: Explanation takes longer than classifier timeout
- **WHEN** 解释模型分别在第 9 秒、第 61 秒或第 479 秒返回有效结果，未触及解释的 480 秒截止时间
- **THEN** 解释成功，不受 auto 分类器的 8 秒上限截断

#### Scenario: Explanation exceeds its deadline
- **WHEN** 模型在 480 秒截止时间内没有完成
- **THEN** 返回 `permission.explain.timeout`，结束或取消本次解释的等待，审批仍未被批准

### Requirement: Preserve the existing Server HTTP contract

系统 SHALL 通过现有 `GET /api/v2/permission/{requestID}/explain` 接口提供解释，使用现有连接凭据，无请求体，保持既有响应结构与接口可见性；v1 SHALL 不新增该接口。

#### Scenario: Authentication and version constraints remain enforced
- **WHEN** 未认证客户端调用 v2 解释接口，或已认证客户端调用 v1 同名路径
- **THEN** 分别返回 HTTP 401 和 HTTP 404，模型出站次数为 0

### Requirement: Verify the successful production path

系统 SHALL 在完整服务验证中由公开 API 创建会话并触发真实工具审批，通过 Server HTTP 接口请求解释，检查实际模型出站调用与成功响应；单独验证不存在请求或注入最终解释结果 SHALL 不计为该能力的成功验收。

#### Scenario: Full service regression exercises the real explainer
- **WHEN** 完整 Server 以顶层开关、生产装配和可控模型上游启动，公开 prompt 接口产生待审批工具调用后请求解释
- **THEN** 上游实际收到该工具的解释请求，返回的解释等于事先指定的字面值，审批保持 Pending；关闭开关、移除依赖声明或跳过模型调用中任一回归均使相应测试失败
