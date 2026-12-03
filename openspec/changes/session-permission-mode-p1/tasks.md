# 会话权限模式模块实施清单

本次只生成文档，下列任务均未开始。业务行为确认不等同于立即开发；按用户安排，其他模块也逐项对齐后再组织开发。配置读取任务依赖配置插件交付 design.md D1-7 中的公共服务，不能在权限侧创建替代配置接口后宣称接入完成。

## 1. 会话权限模式

文件（缩写与 design.md 文件结构表一致）：

- C/src/permission/session_permission_mode.rs（依据 design.md::D1-2、D1-3）
- S/src/permission/session_permission_mode.rs（依据 design.md::D1-1、D1-3、D1-8）
- P/src/permission_evaluate/session_permission_mode.rs（依据 design.md::D1-2、D1-4～D1-8）
- P/src/permission_evaluate/evaluate_permission.rs（依据 design.md::D1-3、D1-9）
- P/src/plugin/permission_evaluate.rs（依据 design.md::D1-1、D1-7）
- P/tests/session_permission_mode.rs（依据 design.md::Test Design）
- P/tests/support/permission_evaluate.rs（依据 design.md::D1-9、Test Design）
- P/tests/permission_mode.rs（依据 design.md::D1-8、D1-9）
- P/tests/permission_rules.rs（依据 design.md::D1-2、D1-9）
- P/tests/permission_approval_effects.rs（依据 design.md::D1-8、D1-9）
- docs/permission-framework.md（依据 design.md::D1-9）
- scripts/cordis_api_audit/api_reference_content.py（依据 design.md::D1-9）
- docs/rust-cordis-api/index.html（依据 design.md::D1-9，仅生成）

- [x] 1.1 编写公开行为测试的初始化与选择组：sdv_mode_explicit_initial、sdv_mode_config_initial、sdv_mode_config_fallback、sdv_mode_existing_lookup、sdv_mode_explicit_update、sdv_mode_explicit_rejection、sdv_mode_invalid_config、sdv_mode_working_directory；覆盖 Review Focus 1、2 — anchor: P/tests/session_permission_mode.rs。
- [x] 1.2 调整公共契约及 Service 转发：set 接收 Option<String> 并返回 SessionSnapshot；增加 pre_plan_mode 和会话路径字段；删除 create，保留 CAS — anchor: C/src/permission/session_permission_mode.rs::ManageSessionPermissionMode、C/src/permission/session_permission_mode.rs::SessionSnapshot、S/src/permission/session_permission_mode.rs::SessionPermissionModeService。
- [x] 1.3 实现 set/get 共用分支、输入错误及版本提交；按显式模式/内存记录/配置/default 的已定规则处理 — anchor: P/src/permission_evaluate/session_permission_mode.rs::set_session_permission_mode、P/src/permission_evaluate/session_permission_mode.rs::get_session_permission_mode。
- [x] 1.4 配置插件公共 get_merged_settings 服务契约交付后，先挂载同契约可控配置服务，按 D1-7 声明消费依赖并读取 permissions.defaultMode；服务缺失/失败回退 default。真实配置插件可用后完成同目录与缺省目录的组合验证；不得用权限专用读取回调替代 — anchor: P/src/plugin/permission_evaluate.rs::PermissionEvaluatePlugin::apply、P/src/permission_evaluate/session_permission_mode.rs、P/tests/support/permission_evaluate.rs。
- [x] 1.5 编写 plan 与仅内存行为测试：sdv_mode_plan_remember、sdv_mode_plan_restore、sdv_mode_plan_explicit_exit、sdv_mode_plan_restore_missing、sdv_mode_restore_idempotent、sdv_mode_memory_only；覆盖 Review Focus 3 和六模式组合 — anchor: P/tests/session_permission_mode.rs。
- [x] 1.6 实现 plan 记录与独立恢复；原模式包括 bypass；无前置记录恢复 default；失败保留旧记录 — anchor: P/src/permission_evaluate/session_permission_mode.rs::set_session_permission_mode、P/src/permission_evaluate/session_permission_mode.rs::restore_session_permission_mode。
- [x] 1.7 编写清理、隔离、并发与授权回归：sdv_mode_remove_scope、sdv_mode_memory_reset、sdv_mode_scope_isolation、sdv_mode_invalid_scope、sdv_mode_concurrent_initial、sdv_mode_concurrent_choice、sdv_mode_grant_replay、sdv_mode_grant_missing、sdv_mode_custom_id；覆盖 Review Focus 4、5 — anchor: P/tests/session_permission_mode.rs。
- [x] 1.8 实现共享写锁、完整提交、remove 及 CAS 兼容；无独立任务运行时 — anchor: P/src/permission_evaluate/session_permission_mode.rs::remove_session_permission_mode、P/src/permission_evaluate/session_permission_mode.rs::compare_and_set_session_permission_mode。
- [x] 1.9 迁移内部 get 调用、open 辅助和测试用服务代理；适配显式目标的新参数及返回类型，为 SessionSnapshot 构造补新字段。保留旧框架与审批效果有效回归 — anchor: P/src/permission_evaluate/evaluate_permission.rs::EvaluatePermission::evaluate_permission、P/tests/support/permission_evaluate.rs、P/tests/permission_mode.rs、P/tests/permission_rules.rs、P/tests/permission_approval_effects.rs。
- [x] 1.10 执行受影响 crate 的测试、check、clippy 和格式检查；扫描残余 create 调用；运行 python -B scripts/check_test_layout.py。仅当新模块行为和旧业务回归均通过时标记完成 — anchor: P/tests/session_permission_mode.rs。
- [x] 1.11 更新实现导读、原 API 行为审查输入，运行 python -B scripts/cordis_api_audit/build_api_reference.py 及 --check；审查过期测试、临时产物和被替代文档并按用途清理 — anchor: docs/permission-framework.md、scripts/cordis_api_audit/api_reference_content.py、docs/rust-cordis-api/index.html。
