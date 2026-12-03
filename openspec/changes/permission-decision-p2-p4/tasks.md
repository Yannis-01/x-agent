# 权限决策主流程一期实施清单（p2、p3、p4）

本次只生成文档，下列任务均未开始。用户审查通过后才进入开发。三处外部依赖（配置插件读写方法、会话模块工作目录查询、工具模块 `tool.waterfall` 事件）在提供之前，相关任务只完成调用位置与内部验证，并在任务说明中注明未联通。

## 2. 规则加载与判断

文件: `C/src/permission_rules/model.rs`、`P/src/permission_rules/parse_permission_rules.rs`、`P/src/permission_rules/builtin_permission_rules.rs`、`P/src/permission_rules/preprocess_permission_command.rs`、`P/src/permission_rules/parse_permission_command.rs`、`P/src/permission_rules/match_permission_rules.rs`、`P/src/permission_rules/load_permission_rules.rs`、`P/src/permission_rules/evaluate_permission_rules.rs`、`P/src/permission_rules/manage_permission_rules.rs`、`P/tests/permission_rules_evaluate.rs`

- [x] 2.1 编写规则测试：sdv_rules_priority、sdv_rules_tool_allow_blocked、sdv_rules_builtin_ask_override、sdv_rules_builtin_deny、sdv_rules_preprocess、sdv_rules_virtual、sdv_rules_cmd_invocation、sdv_rules_syntax_split；覆盖 Review Focus 3 — anchor: P/tests/permission_rules_evaluate.rs
- [x] 2.2 增加规则来源字段，实现规则字符串解析 — anchor: P/src/permission_rules/parse_permission_rules.rs::parse_permission_rule ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::RuleMatcher
- [x] 2.3 按清单写入内置拒绝与内置询问规则常量 — anchor: P/src/permission_rules/builtin_permission_rules.rs::builtin_permission_rules ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::5.8. 内置规则
- [x] 2.4 实现命令预处理与子命令拆分 — anchor: P/src/permission_rules/preprocess_permission_command.rs::preprocess_permission_command ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::BashContentMatcher::match_content
- [x] 2.5 实现 Bash、PowerShell 与文件路径的内容匹配 — anchor: P/src/permission_rules/match_permission_rules.rs ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::ContentMatcher::match_content
- [x] 2.6 实现规则判断顺序并返回结果 A 及原因 — anchor: P/src/permission_rules/evaluate_permission_rules.rs::evaluate_permission_rules ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::RuleMatcher::evaluate
- [x] 2.7 实现从配置插件读取规则并整批写入规则存储；读取方法未提供时保留中文 TODO 并使用插件配置的初始规则 — anchor: P/src/permission_rules/load_permission_rules.rs::load_permission_rules ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::RuleLoader::load_all
- [x] 2.8 用 tree-sitter 实现命令语法分析：按语法树拆分命令，识别命令位置的 cmd 及多层嵌套调用，文字中的 cmd 不算 — anchor: P/src/permission_rules/parse_permission_command.rs::invokes_cmd ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/01-evaluate-permission.md::内置规则匹配预处理

## 3. 权限决策编排

文件: `C/src/permission/permission_mode.rs`、`C/src/permission/model.rs`、`S/src/permission/get_permission_mode.rs`、`P/src/permission_modes/*.rs`、`P/src/permission_evaluate/check_system_permission_whitelist.rs`、`P/src/permission_evaluate/check_path_in_working_directory.rs`、`P/src/permission_evaluate/check_permission_path_safety.rs`、`P/src/permission_evaluate/evaluate_permission.rs`、`P/src/permission_evaluate/get_permission_check_rules.rs`、`P/src/permission_evaluate/merge_permission_results.rs`、`P/tests/permission_decision.rs`、`P/tests/support/permission_evaluate.rs`

- [x] 3.1 编写决策测试：sdv_mode_decision_matrix、sdv_mode_auto_unavailable、sdv_mode_denial_threshold、sdv_mode_auto_strip_rules、sdv_whitelist_entries、sdv_path_safety_deny_kept、sdv_path_safety_external_allow、sdv_path_safety_dotfile_cdgit、sdv_orchestration_whitelist_first、sdv_orchestration_rule_deny_short_circuit、sdv_orchestration_examples、sdv_input_missing_read_only；覆盖 Review Focus 1、2、4 — anchor: P/tests/permission_decision.rs
- [x] 3.2 调整模式接口与请求资料：`evaluate_permission_mode`、`input` 改为 JSON 值、`Evaluation` 增加规则结果与路径判断能力；迁移 Service 包装与测试辅助 — anchor: C/src/permission/permission_mode.rs::PermissionMode::evaluate_permission_mode ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::PermissionModeStrategy::decide
- [x] 3.3 实现 default、plan、acceptEdits、bypassPermissions、dontAsk 五种模式 — anchor: P/src/permission_modes ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::6.3. 内置 6 种模式实现
- [x] 3.4 实现 auto 模式与分类器调用，不可用时只读放行、写拒绝 — anchor: P/src/permission_modes/auto_mode.rs::evaluate_permission_mode ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::AutoMode::decide
- [x] 3.5 实现系统白名单 12 项检查，会话相关路径由会话权限记录提供 — anchor: P/src/permission_evaluate/check_system_permission_whitelist.rs::check_system_permission_whitelist ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::check_system_whitelist
- [x] 3.6 实现允许目录集合、路径归一化与目录内判断 — anchor: P/src/permission_evaluate/check_path_in_working_directory.rs::is_path_in_working_directory ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::PathChecker::is_path_in_working_directory
- [x] 3.7 实现路径安全检查的三个步骤 — anchor: P/src/permission_evaluate/check_permission_path_safety.rs::check_permission_path_safety ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::check_path_safety
- [x] 3.8 重写 `evaluate_permission` 为四层编排并返回三态；工作目录查询与事件入口保留中文 TODO；保留通过可选检查项接入规则的方式，结果 A 为 Deny 时立即返回，删除不再使用的结果合并代码 — anchor: P/src/permission_evaluate/evaluate_permission.rs::evaluate_permission ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/13-three-layers-design.md::DecisionEngine::evaluate_permission

## 4. 权限询问与回答

文件: `P/src/permission_approval/config.rs`、`P/src/permission_approval/process_permission_approval.rs`、`P/src/permission_approval_effects/settings_rule_grant.rs`、`P/tests/permission_approval_reply.rs`、`P/tests/permission_approval_requests.rs`

- [x] 4.1 编写审批测试：sdv_approval_no_timeout、sdv_approval_timeout、sdv_approval_timeout_streak、sdv_approval_reject_cascade、sdv_approval_once_isolated、sdv_approval_always_effects、sdv_approval_always_rule_applies、sdv_approval_effect_failure；覆盖 Review Focus 5 — anchor: P/tests/permission_approval_reply.rs
- [x] 4.2 默认超时改为可选，未配置、0 或负数永不超时 — anchor: P/src/permission_approval/config.rs::ApprovalConfig ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/08-reply-permission.md::permissionWaitTimeoutMs
- [x] 4.3 拒绝提交后级联取消同作用域的其他等待中的请求 — anchor: P/src/permission_approval/process_permission_approval.rs::reply_permission_approval ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/08-reply-permission.md::级联拒绝说明
- [x] 4.4 新增写入配置的始终允许方案；配置写入方法未提供时保留中文 TODO — anchor: P/src/permission_approval_effects/settings_rule_grant.rs ← D:/codeDevelopment/rust/CodeAgentDesign/system_spec/内核/权限与安全/详细设计/08-reply-permission.md::always 规则持久化方式
- [x] 4.5 迁移与已确认行为冲突的旧断言，执行测试、check、clippy、格式与测试布局检查；更新导读与 API 行为说明 — anchor: P/tests/permission_approval_requests.rs
- [x] 4.6 实现工具运行时询问的处理器：把询问转成审批请求并等待回复，映射为允许、拒绝、取消或不可用；路由判断同步且无副作用。挂载到工具模块的 ToolAskHandlerPlugin 待其代码合并进本分支后接入 — anchor: P/src/permission_approval/handle_tool_execute_ask.rs::HandleToolExecuteAsk
- [x] 4.7 按事件清单发出五个通知事件（permission.asked / replied / timeout / mode_changed / rules_updated），每个事件带微秒时间戳 timestamp — anchor: crates/core/contracts/core-services/src/permission/events.rs
- [x] 4.8 权限侧接入配置读取入口 ReadPermissionSettings（默认模式、规则、额外目录、审批超时、bypass 禁用）、会话元数据存储入口 StoreSessionPermissionMode 和会话工作目录入口 ReadSessionDirectory；真实服务对接待对应模块进入本分支后完成（见 config.rs 的中文 TODO）— anchor: crates/core/plugins/agent-permissions-and-security/authorization-and-approval/src/permission_evaluate/config.rs
