## Context

需求见 `proposal.md`。本 change 在 `permission-explain-repair-p1` 之后实施，沿用其中的共享模型文本适配器和独立解释组件。

### 现状

- auto 分类器（`crates/core/plugins/agent-permissions-and-security/permission/src/permission_modes/model_auto_classifier.rs`）和风险解释（`crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/explain_permission.rs`）都通过 `CompleteModelText::complete_text` 调用模型。
- 共享适配器 `crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/complete_model_text.rs::complete_with_runtime` 调用 `prepare_call(None, None)`，没有传目标模型，因此每次都使用配置里的默认模型。
- 模型侧已提供 `resolve_role(role, session_id, scope)`：由模型选择服务 `codeagent.model.selection`（`crates/core/contracts/model-selection-contracts/src/services/model_selection.rs::ModelSelector`）发布，实现在 `crates/core/plugins/model-management/model-selection/src/plugin.rs::Selection::resolve_role`。它按会话范围确定查找范围，优先使用会话主模型所在接入方的小模型，并在小模型不存在时自行回退，只在没有可用模型时返回错误。
- 指定模型调用使用 `prepare_call` 的目标参数（接入方 ID 加模型 ID），上下文压缩已在这样使用。
- 两个插件目前都没有声明对模型选择服务的依赖。

### 横切约定

策略: 自主设计
参考源: 无；行为依据是本 change 的规格。

- 不修改模型侧的 `resolve_role`、模型目录和外部契约仓；调用方不实现回退。
- Cordis 服务访问使用 `get` 返回的引用和 `call`/`call_async`；两个插件把模型选择服务声明为依赖。
- 解释组件仍不持有审批状态；模型选择服务的变化只重建解释组件。
- 沿用现有 Tokio 运行时，不新增三方依赖；新增的 `model-selection-contracts` 与 `agent-runtime-contracts` 是工作区内已有的契约包。
- 模型输入、输出和模型资料不写入日志；测试放在 crate 同级的 `tests/`。

### 知识路由

tags: [async]
routed_skills: [rust-async]

本次只增加一次同步的服务调用，没有引入新的并发结构。Project Brain 与源仓图谱在本机不可用，结论以仓库源码为准。

## Goals / Non-Goals

**Goals:** auto 分类和风险解释使用模型侧解析出的小模型；调用方只做角色查询和传参。

**Non-Goals:** 不改变模型侧的回退规则；不改变等待上限、提示词、解析规则和 HTTP 接口；不为其他使用默认模型的功能指定模型。

## Decisions

### 文件结构

| 文件 | 职责 | 依据 | 归属任务 |
|---|---|---|---|
| `crates/core/plugins/agent-permissions-and-security/permission/Cargo.toml` | 引入模型选择契约与轮次接纳范围 | `specs/permission-model-role/spec.md:9-17` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/complete_model_text.rs` | 角色查询、传入会话、把结果作为调用目标 | `specs/permission-model-role/spec.md:9-21` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission/src/permission_modes/model_auto_classifier.rs` | 分类时传入会话 | `specs/permission-model-role/spec.md:27-29` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission/src/plugin/permission_evaluate.rs` | 权限插件声明模型选择服务并启用按角色调用 | `specs/permission-model-role/spec.md:19-21` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin/permission_explanation.rs` | 解释组件声明模型选择服务并启用按角色调用 | `specs/permission-model-role/spec.md:19-21` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/explain_permission.rs` | 解释时传入审批请求的会话 | `specs/permission-model-role/spec.md:31-37` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission/tests/permission_model_completion.rs` | 适配器的角色查询、传参与失败 | `specs/permission-model-role/spec.md:9-37` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission/tests/permission_auto_model.rs` | auto 分类实际使用小模型 | `specs/permission-model-role/spec.md:11-13` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/tests/plugin/permission_explanation.rs` | 解释实际使用小模型并传入会话 | `specs/permission-model-role/spec.md:31-37` | 1 |
| `crates/core/plugins/agent-permissions-and-security/permission-approval/tests/permission_model_features.rs` | 角色查询失败时的解释结果 | `specs/permission-model-role/spec.md:19-21` | 1 |
| `docs/permission-framework.md` | 说明两项能力使用小模型 | `specs/permission-model-role/spec.md:9-17` | 1 |

### D1-1. 在共享适配器里做角色查询

`ModelServiceTextCompletion` 增加“按角色调用”选项，auto 分类和风险解释都启用它。每次调用按以下顺序执行：

1. 通过插件上下文取得模型选择服务；取不到时返回 `ModelTextError::Unavailable { stage: Role }`。
2. 调用 `resolve_role(ModelRole::Small, 会话 ID, 作用范围)`。会话 ID 由调用方传入；作用范围使用启动器范围，因为权限与审批调用不携带用户归属信息。
3. 查询返回错误时返回 `Unavailable { stage: Role }`，不发起模型请求。
4. 把返回的模型作为 `prepare_call` 的目标（接入方 ID 和模型 ID 都传入），其余参数保持现状。

调用方不对查询结果做判断：返回什么模型就使用什么模型，包括模型侧回退后返回的模型。

`CompleteModelText::complete_text` 增加会话参数（`Option<&str>`），因为角色查询需要会话来确定优先接入方。目前只有 auto 分类和风险解释两个调用方，测试里的模型替身同步调整签名。

备选做法是由 auto 分类器和解释器各自查询模型再传给适配器，这会让两处重复同一套查询和错误映射，所以不采用。

### D1-2. 调用方传入会话

- auto 分类器传入 `eval.session.session_id`。
- 解释器在查询到审批请求后，传入审批请求的会话 ID（`view.scope.session`）；请求没有会话时传空。

解释组件因此在查询审批请求之后才调用模型，顺序不变。

会话只用来让模型侧优先选择同一接入方的小模型。模型选择服务按会话查询并返回“会话不存在”时，适配器不带会话再查询一次；这是对会话参数的处理，不涉及选择哪个模型，调用方仍然原样使用查询结果。

### D1-3. 依赖声明

权限插件和解释组件在依赖声明里加入 `ModelSelector`。模型选择服务在服务端启动时先于这两者挂载；它发生变化时，依赖它的组件会重建，解释组件的重建不影响审批请求（沿用已有测试验证）。

### D1-4. 错误与等待上限

新增的 `Role` 阶段归入现有的“模型不可用”：auto 模式沿用分类器不可用的处理，风险解释返回 `permission.explain.model_unavailable`。等待上限不变：auto 分类沿用模型运行时的 8 秒策略，风险解释 480 秒。

## Risks / Trade-offs

- [每次调用多一次服务查询] → 查询读取内存中的模型目录，开销远小于模型请求；不在调用方缓存，以保证配置变化后立即生效。
- [模型侧回退到的模型与预期不同] → 这是 `resolve_role` 的行为，调用方原样使用；需要调整时由模型侧修改。
- [新增依赖导致插件重建] → 权限插件的现有依赖里已包含会触发重建的服务；用已有测试确认解释组件重建不取消审批请求。
- [未配置小模型时仍使用非小模型] → 在文档中说明需要在模型配置里填写小模型。

## Migration Plan

1. 先写 RED 测试并确认它们在当前实现下失败。
2. 实现角色查询和传参，跑到 GREEN。
3. 重跑权限与审批两个 crate 的测试和服务端集成测试。
4. 回滚时整体回退本 change，不保留部分接线。

## Test Design

### 测试策略

- 适配器级测试用记录参数的模型选择服务替身和可控的模型上游，断言角色、会话和实际请求里的模型。
- 端到端测试使用真实的模型选择服务和模型目录，目录里把主模型和小模型声明为两个不同的模型。
- 既有测试里的模型替身随 `complete_text` 的签名一起调整。

### Spec → Test 映射

| 行为 | 前置 | Test Function | Type | 期望值 |
|---|---|---|---|---|
| 已配置小模型 | 选择服务返回小模型 B，默认模型是 A | `sdv_completion_uses_the_resolved_small_model` | sdv | 上游请求里的模型是 B `[spec:11-13]` |
| 模型侧回退 | 目录没有 `Small`，选择服务返回模型 C | `sdv_completion_uses_the_model_returned_by_fallback` | sdv | 上游请求里的模型是 C `[spec:15-17]` |
| 角色查询失败 | 选择服务返回错误，或未挂载 | `sdv_completion_reports_unavailable_when_role_resolution_fails` | sdv | 结果是 `Unavailable { stage: Role }`，上游请求 0 次 `[spec:19-21]` |
| 解释在角色查询失败时 | 解释组件存在，选择服务返回错误 | `sdv_explainer_distinguishes_failure_stages`（扩充） | sdv | `permission.explain.model_unavailable` `[spec:19-21]` |
| auto 分类传入会话 | 适配器收到会话 ID 为 `s1` 的调用 | `sdv_completion_passes_the_session_to_role_resolution` | sdv | 选择服务收到 `Small` 和 `s1` `[spec:27-29]` |
| 解释传入审批会话 | 审批请求的会话是 `s2` | `sdv_explanation_passes_the_approval_session_to_role_resolution` | sdv | 选择服务收到 `Small` 和 `s2` `[spec:31-33]` |
| 审批没有会话 | 审批请求的会话为空 | `sdv_explanation_passes_the_approval_session_to_role_resolution` | sdv | 选择服务收到的会话为空 `[spec:35-37]` |
| 等待上限不变 | 小模型 9 秒后回复 | `sdv_explanation_uses_auxiliary_deadline` | sdv | 解释成功，auto 分类失败 `[spec:43-45]` |
| auto 分类实际使用小模型 | 真实选择服务，主模型 A、小模型 B | `sdv_auto_classifier_uses_the_resolved_small_model` | sdv | 上游请求里的模型是 B `[spec:11-13]` |
| 解释实际使用小模型 | 真实选择服务，主模型 A、小模型 B | `sdv_explanation_uses_the_resolved_small_model` | sdv | 解释成功，上游请求里的模型是 B `[spec:11-13]` |
| Review Focus：调用方自行回退 | 选择服务返回非小模型 | `sdv_completion_uses_the_model_returned_by_fallback` | sdv | 调用方不另选模型 `[spec:15-17]` |
| Review Focus：查询结果没有传入调用 | 选择服务返回小模型 B | `sdv_completion_uses_the_resolved_small_model` | sdv | 请求里的模型是 B `[spec:11-13]` |
| Review Focus：会话参数丢失 | 调用带有会话 ID | `sdv_completion_passes_the_session_to_role_resolution`、`sdv_explanation_passes_the_approval_session_to_role_resolution` | sdv | 选择服务收到对应会话 `[spec:27-37]` |
| Review Focus：选择服务变化影响审批 | 审批等待中，模型相关服务重新发布 | `sdv_explainer_restart_does_not_resolve_approval` | sdv | 审批仍为 Pending，解释可恢复 `[spec:19-21]` |

## Review Focus

1. 调用方悄悄退回到默认模型：`1.1/1.3` 用“模型侧回退”用例确认调用方原样使用查询结果。
2. 查询成功但没有把模型传给调用：`1.1/1.3` 用“已配置小模型”用例确认请求里是小模型。
3. 会话参数在某一层丢失：`1.1/1.4/1.6` 分别在适配器和解释组件上确认选择服务收到了会话。
4. 新增依赖让解释组件在审批等待期间重建：`1.6` 重跑解释组件重建用例，确认审批不被取消。
5. 共享适配器的改动影响其他调用方：目前只有 auto 分类和风险解释两个调用方，`1.4` 重跑既有 auto 分类用例确认行为不变。
