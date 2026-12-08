## 1. 权限解释调用链修复

文件:

- `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin/permission_explanation.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin/permission_approval.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/src/lib.rs`
- `crates/core/bootstrap/src/service/runtime_plugins.rs`
- `crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/complete_model_text.rs`
- `crates/core/plugins/agent-permissions-and-security/permission/Cargo.toml`
- `crates/core/plugins/agent-permissions-and-security/permission/src/permission_modes/model_auto_classifier.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/permission_approval/explain_permission.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/services/permission_approval/explain.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/explain_permission.rs`
- `crates/core/bootstrap/src/permission_http.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/tests/plugin/permission_approval.rs`
- `crates/core/plugins/agent-permissions-and-security/permission-approval/tests/permission_model_features.rs`
- `crates/core/plugins/agent-permissions-and-security/permission/tests/permission_model_completion.rs`
- `crates/core/bootstrap/tests/permission_explain_server.rs`
- `crates/core/bootstrap/tests/unit/permission_http/tests.rs`
- `docs/permission-framework.md`

这是一个仅针对 Server 的修复 phase，包含模型依赖声明、错误传播和 480 秒时间策略；SDK 生成、接口公开与 TUI 接线均不在范围内。

- [x] 1.1 先写并运行真实插件上下文与完整 Server 的 RED 测试：`sdv_server_explains_pending_tool`、`sdv_explainer_late_model_keeps_pending_request`、`sdv_explainer_restart_does_not_resolve_approval`、`sdv_server_explain_auth_and_version`。覆盖 design Test Design 中对应场景与 Review Focus 1/3；纠正开关层级；首个模型响应必须产生真实工具询问，不能替换最终解释服务。anchor: `crates/core/bootstrap/tests/permission_explain_server.rs`；anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/tests/plugin/permission_approval.rs`。
- [x] 1.2 按 D1-1 新建并挂载独立解释组件，在其 inject 中声明审批、配置及两种模型入口；从审批状态组件撤去解释服务装配，更新模块导出及宿主绑定；保持同一 L2/crate。运行 1.1 到 GREEN，并检查解释重建期间审批仍 Pending、执行次数为 0。anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin/permission_explanation.rs::PermissionExplanationPlugin`；anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin/permission_approval.rs::PermissionApprovalPlugin::apply`；anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin.rs`；anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/src/lib.rs`；anchor: `crates/core/bootstrap/src/service/runtime_plugins.rs::mount_permissions`。
- [x] 1.3 写并运行失败分类与解析的 RED 测试：`sdv_explainer_disabled_never_calls_model`、`sdv_explainer_distinguishes_failure_stages`、`sdv_explainer_rejects_invalid_model_reply`，扩充 `sdv_explanation_parsing` 与 `explain_response_follows_sdk_shape`。按 design 的全部字面量输入逐项覆盖，包括两种额外内部失败、缺省/false/嵌套 true、敏感错误夹具、三种合法 risk 及集合外值；归属 Review Focus 2/4。anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/tests/permission_model_features.rs`；anchor: `crates/core/bootstrap/tests/unit/permission_http/tests.rs`。
- [x] 1.4 按 D1-3 实施 ModelTextError 与解释 Outcome，保留具体失败阶段，更新 Service 转发与 HTTP 固定字符串映射，调整 auto 分类器显式错误转换和测试 completion 的签名。禁止从错误原文推断阶段，禁止把阶段错误转成 None；运行 1.3 到 GREEN。anchor: `crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/complete_model_text.rs::CompleteModelText`；anchor: `crates/core/plugins/agent-permissions-and-security/permission/src/permission_modes/model_auto_classifier.rs::ModelAutoClassifier`；anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/permission_approval/explain_permission.rs::ExplainPermission`；anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/src/contracts/services/permission_approval/explain.rs::ExplainPermissionService`；anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/src/permission_approval/explain_permission.rs::ModelPermissionExplainer`；anchor: `crates/core/bootstrap/src/permission_http.rs::explain_permission`。
- [x] 1.5 写并运行时间策略的 RED 测试：`sdv_explanation_uses_auxiliary_deadline`、`sdv_completion_timeout_covers_both_backends`，验证第 9、61、479 秒的正常回复，以及 runtime/Provider 在 479 秒仍等待、480 秒超时；仅在 Tokio 开发依赖启用 test-util，以暂停时钟覆盖长时间边界，保留短 timeout 回归及 auto 分类用途不变断言；归属 Review Focus 5。anchor: `crates/core/plugins/agent-permissions-and-security/permission/tests/permission_model_completion.rs`；anchor: `crates/core/plugins/agent-permissions-and-security/permission/Cargo.toml`。
- [x] 1.6 按 D1-2 添加显式调用用途；解释组件使用 Auxiliary，并显式设置 `with_timeout(Duration::from_secs(480))`；共享适配器缺省超时和默认 AutoClassifier 保持不变；把两个模型入口放入相同 timeout 边界，并处理 runtime cancellation。运行 1.5 和原 `auto_mode_decides_by_the_mounted_model_service` 到 GREEN，确保没有将所有共享调用改成 Auxiliary。anchor: `crates/core/plugins/agent-permissions-and-security/permission/src/permission_evaluate/complete_model_text.rs::ModelServiceTextCompletion`；anchor: `crates/core/plugins/agent-permissions-and-security/permission-approval/src/plugin/permission_explanation.rs::PermissionExplanationPlugin::apply`。
- [x] 1.7 更新配置位置、Server HTTP 调用示例、固定失败原因及组件生命周期文档；使用新运行包、隔离配置与本机模型重跑原 Bash 审批解释探针，确认 success=true 且正文可展示。保存脱敏证据到忽略目录，不能只以路由 200 或模型主对话正常代替解释成功。anchor: `docs/permission-framework.md`。
- [x] 1.8 完成与变更相称的测试、`python -B scripts/check_plugin_boundaries.py`、`python -B scripts/check_test_layout.py`、`cargo check --workspace --all-targets --locked`；审查并清理已被正式回归替代的诊断代码、临时配置及无恢复用途的夹具/脚本，保留仍用于未关闭验收的证据并说明原因。提交时按仓库 commit 模板；本设计阶段不提交代码修复。
