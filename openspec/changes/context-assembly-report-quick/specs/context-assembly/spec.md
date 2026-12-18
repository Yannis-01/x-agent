## ADDED Requirements

### Requirement: 自留项工具 token 计入

`token_usage` 自留项 SHALL 把当前会话工具清单的工具定义 token 与会话消息 token 一并交给计量服务，工具清单取自已发布的 `ToolCatalogService`。工具目录服务缺席或查询失败时，该自留项 MUST NOT 产出附件（保持现有 `None` 语义，不按「只有消息」少报），并 MUST 留一条 debug 说明原因。

#### Scenario: 工具目录在场
- **WHEN** 工具目录服务已发布且返回 3 个工具定义，计量服务对每条工具计 5 token、每条消息计 10 token
- **THEN** 自留项文本为 `Current context usage: {消息token + 15} tokens.`，且不再把工具清单传成空表

#### Scenario: 工具目录缺席
- **WHEN** 工具目录服务未发布
- **THEN** 本轮不产出 `token_usage` 附件，并留下带原因的 debug 记录

### Requirement: 分类与明细的缺口留痕

`/context` 报告 SHALL 在分类计量与四类明细的提供方缺席或报错时按 0 / 空表返回，同时留下带分类名的 debug 记录；代码注释 MUST 用 `NOTE(...)` 区分「提供方已发布、此分支为防御性 fail-open」与「该维度缺数据来源、缺什么」，MUST NOT 继续使用「provider not implemented」这类过时标注。自动压缩阈值 MUST 说明归属 compact-auto。

#### Scenario: 计量服务缺席
- **WHEN** `ContextTokenMeterService` 未发布时请求 `/context`
- **THEN** `memory` / `skills` 分类为 0、四类明细为空表，报告仍成功返回，`autoCompactThreshold` 为 `null`

#### Scenario: 技能与 agent 分类读目录清单
- **WHEN** 技能目录与子代理目录已发布
- **THEN** `Skill` 分类按 frontmatter 逐条估算求和、`Agents` 分类按非内置 agent 定义估算求和，明细逐条给出 name 与 tokens

#### Scenario: 记忆分类缺加载器
- **WHEN** 请求 `/context` 且仓内没有按会话读盘的记忆文件加载器
- **THEN** `memory` 分类为 0、`memoryFiles` 为空，并留下 `context_category_unavailable` debug，报告不失败


### Requirement: 提示词段由内容所属域注册

系统提示词段 SHALL 由内容所属的业务域注册：延迟工具检索指引（`tool_search_guidance`）归工具域（`tool-deferred-discovery`），按 `ToolCatalogService` 本次请求的清单判断是否产出；附加工作目录归权限域；环境信息段留在 context-prompt，按 `PromptOpts.session_id` 向会话服务取 cwd。context-prompt MUST NOT 直接查询工具目录或其他业务域。`memory` 段 MUST NOT 以固定文本或伪造内容注册。

#### Scenario: 延迟工具在场
- **WHEN** 本次请求的工具清单包含 `ToolSearch` 或 `ExecuteTool`
- **THEN** 系统提示词包含一段说明延迟工具需先检索再执行的内容，由工具域负责产出

#### Scenario: 无延迟工具
- **WHEN** 工具清单为空或不含检索/执行工具
- **THEN** 该段输出空串并被空段过滤，不占用提示词

### Requirement: 附加工作目录由权限域注入

附加工作目录 SHALL 由权限域注册的系统提示词段（`additional_working_directories`）渲染：段落按 `PromptOpts.session_id` 读该会话的会话级额外目录，没有目录时输出空串；段随插件代次注销。提示词组装入参 MUST NOT 携带目录清单，context 也 MUST NOT 查询权限域。

#### Scenario: 会话有额外目录
- **WHEN** 会话通过创建参数或接口添加了额外工作目录
- **THEN** 系统提示词里出现该目录清单，内容由权限域负责

#### Scenario: 没有额外目录
- **WHEN** 会话没有任何额外工作目录
- **THEN** 该段输出空串并被空段过滤，不占用提示词

### Requirement: 组装入参只带会话与模型

`PromptOpts` SHALL 只包含 `session_id` 与 `model`；工具清单、附加工作目录、MCP 连接指令等 MUST 由各业务域注册的段落自行取数。段落求值 MUST NOT 依赖组装入参里的内容载体。

#### Scenario: 段落自行取数
- **WHEN** 组装器求值环境信息段或延迟工具指引段
- **THEN** 段落经运行上下文向会话服务 / 工具目录取数，而不是从入参读取

### Requirement: 明细由业务域回填

`/context` 的四类明细 SHALL 由对应业务域订阅 `post/context/analyze` 回填：技能域回填 `skill_info`、子代理域回填 `agents`；context 侧只提供空种子，并按明细汇总 `memory` / `skills` 分类值。业务域 MUST NOT 被 context 反向依赖。

#### Scenario: 技能明细回填后分类可见
- **WHEN** 技能域订阅在位且会话目录下有可见技能
- **THEN** `skill_info` 出现逐条明细，`skills` 分类等于这些明细的 tokens 之和

#### Scenario: 没有订阅方
- **WHEN** 没有任何业务域订阅分析事件
- **THEN** 明细为空、`memory` / `skills` 分类为 0，报告照常返回
