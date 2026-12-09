## 1. 权限模型调用使用小模型

文件:

- `crates/core/plugins/agent-permissions-and-security/permission/Cargo.toml`
- `crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/complete_model_text.rs`
- `crates/core/plugins/agent-permissions-and-security/permission/src/permission_modes/model_auto_classifier.rs`
- `crates/core/plugins/agent-permissions-and-security/permission/src/plugin/permission_evaluate.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin/permission_explanation.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/explain_permission.rs`
- `crates/core/plugins/agent-permissions-and-security/permission/tests/permission_model_completion.rs`
- `crates/core/plugins/agent-permissions-and-security/permission/tests/permission_auto_model.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/tests/plugin/permission_explanation.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/tests/permission_model_features.rs`
- `docs/permission-framework.md`

- [x] 1.1 写并运行 RED 测试：`sdv_completion_uses_the_resolved_small_model`、`sdv_completion_passes_the_session_to_role_resolution`、`sdv_completion_reports_unavailable_when_role_resolution_fails`、`sdv_completion_uses_the_model_returned_by_fallback`。覆盖 spec 的“已配置小模型”“传入会话”“角色查询失败”“模型侧回退”四个场景。anchor: `crates/core/plugins/agent-permissions-and-security/permission/tests/permission_model_completion.rs`。
- [x] 1.2 给权限 crate 增加对模型选择契约和轮次接纳范围的依赖。anchor: `crates/core/plugins/agent-permissions-and-security/permission/Cargo.toml`。
- [x] 1.3 在共享适配器里实现角色查询：`CompleteModelText::complete_text` 增加会话参数；适配器增加“按 `Small` 角色调用”选项，每次调用先查询模型选择服务，再把返回的模型作为 `prepare_call` 的目标；按会话查询返回“会话不存在”时不带会话再查询一次；查询失败映射为 `ModelTextError::Unavailable` 的新阶段 `Role`；不在调用方编写回退。anchor: `crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/complete_model_text.rs::CompleteModelText`；anchor: `crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/complete_model_text.rs::ModelServiceTextCompletion`。
- [x] 1.4 auto 分类器传入 `eval.session.session_id`，权限插件在依赖声明里加入模型选择服务并启用按角色调用；更新测试里的模型替身签名，运行 1.1 到 GREEN。anchor: `crates/core/plugins/agent-permissions-and-security/permission/src/permission_modes/model_auto_classifier.rs::ModelAutoClassifier::classify`；anchor: `crates/core/plugins/agent-permissions-and-security/permission/src/plugin/permission_evaluate.rs::PermissionEvaluatePlugin::inject`。
- [x] 1.5 写并运行 RED 测试：`sdv_auto_classifier_uses_the_resolved_small_model`、`sdv_explanation_uses_the_resolved_small_model`、`sdv_explanation_passes_the_approval_session_to_role_resolution`。模型目录里主模型和小模型是两个不同的模型，断言上游收到的请求使用小模型；审批请求有会话和无会话时，角色查询收到的会话参数分别与之对应。anchor: `crates/core/plugins/agent-permissions-and-security/permission/tests/permission_auto_model.rs`；anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/tests/plugin/permission_explanation.rs`。
- [x] 1.6 解释组件在依赖声明里加入模型选择服务、启用按角色调用，并把审批请求的会话 ID 交给模型调用；运行 1.5 和既有的解释、auto 分类、等待上限用例到 GREEN。anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin/permission_explanation.rs::PermissionExplanationPlugin`；anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/explain_permission.rs::ModelPermissionExplainer`。
- [x] 1.7 更新权限框架文档：两项能力使用模型侧解析出的小模型，回退由模型侧的 `resolve_role` 负责。anchor: `docs/permission-framework.md`。
- [x] 1.8 运行与改动相称的测试、`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`、`cargo check --workspace --all-targets --locked`；审查并清理被替代的测试替身和临时内容。
