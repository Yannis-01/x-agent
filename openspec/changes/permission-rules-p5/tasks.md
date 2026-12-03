## 1. 规则增删查

文件: `crates/core/plugins/agent-permissions-and-security/authorization-and-approval/src/contracts/permission_rules/rule_editing.rs`、`P/src/permission_rules/edit_permission_rules.rs`、`P/src/permission_evaluate/write_permission_settings.rs`

- [x] 1.1 定义 `EditPermissionRules` 接口和 `EditPermissionRulesService` 服务 — anchor: rule_editing.rs
- [x] 1.2 通过配置模块读写各来源的规则 — anchor: P/src/permission_evaluate/write_permission_settings.rs::SettingsPermissionRuleWriter
- [x] 1.3 实现追加规则：来源只读或规则格式错误时拒绝 — anchor: P/src/permission_evaluate/write_permission_settings.rs::add_permission_rule
- [x] 1.4 实现删除规则：精确匹配，不存在返回 RuleNotFound — anchor: P/src/permission_evaluate/write_permission_settings.rs::delete_permission_rule
- [x] 1.5 实现按工作目录查询各来源规则 — anchor: P/src/permission_evaluate/write_permission_settings.rs::load_permission_rules

## 2. 规则变更通知

文件: `P/src/permission_rules/load_permission_rules.rs`、`P/src/plugin/permission_evaluate.rs`

- [x] 2.1 增删后重新加载该工作目录的规则并发送 permission.rules_updated — anchor: P/src/permission_rules/edit_permission_rules.rs::reload
- [x] 2.2 订阅配置变更事件，自动重新加载规则并更新 bypass 禁用设置 — anchor: P/src/plugin/permission_evaluate.rs::ConfigChanged
- [x] 2.3 “始终允许”把允许规则写回配置文件 — anchor: P/src/permission_approval_effects/settings_rule_grant.rs

## 3. 会话模块接入

文件: `P/src/permission_evaluate/session_permission_adapters.rs`

- [x] 3.1 权限模式保存到会话元数据，查询时回读 — anchor: SessionMetaPermissionModeStore
- [x] 3.2 会话工作目录向会话模块查询 — anchor: SessionServiceDirectoryReader
- [x] 3.3 会话关闭事件清理权限记录 — anchor: P/src/plugin/permission_evaluate.rs::SessionClosedEvent

## 4. 验证

- [x] 4.1 挂载真实配置插件的测试：规则增删查、配置变更后重新加载、“始终允许”写回配置 — anchor: P/tests/permission_settings_integration.rs
- [ ] 4.2 和真实会话插件一起验证会话元数据和工作目录的读写（会话插件挂载成本较高，待联调时补充）
