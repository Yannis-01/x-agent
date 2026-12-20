//! 权限编排的配置数据，以及等待外部模块接入的几个临时入口。
use crate::contracts::permission::PermissionFuture;
use std::{fmt, path::PathBuf, sync::Arc, time::Duration};

/// 权限模块需要的那部分配置，对应配置里 permissions 开头的各项。
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionSettings {
    /// 默认权限模式：permissions.defaultMode。
    pub default_mode: Option<String>,
    /// 允许规则：permissions.allow。
    pub allow_rules: Vec<String>,
    /// 拒绝规则：permissions.deny。
    pub deny_rules: Vec<String>,
    /// 询问规则：permissions.ask。
    pub ask_rules: Vec<String>,
    /// 额外工作目录：permissions.additionalDirectories。
    pub additional_directories: Vec<PathBuf>,
    /// 按配置分层的额外工作目录，用来区分每个目录来自哪一层配置。
    pub additional_directory_layers: Vec<AdditionalDirectoryLayer>,
    /// 审批等待超时：permissionWaitTimeoutMs；未配置表示永不超时。
    pub permission_wait_timeout: Option<Duration>,
    /// 是否禁用 bypassPermissions 模式：permissions.disableBypassPermissionsMode。
    pub disable_bypass_permissions: bool,
    /// 是否启用审批风险解释，对应配置项 permissionExplainerEnabled。
    pub explainer_enabled: bool,
    /// 按配置分层的规则；为空时直接使用上面合并后的三组规则。
    pub rule_layers: Vec<super::read_permission_settings::PermissionRuleLayer>,
}

impl Default for PermissionSettings {
    fn default() -> Self {
        Self {
            default_mode: None,
            allow_rules: Vec::new(),
            deny_rules: Vec::new(),
            ask_rules: Vec::new(),
            additional_directories: Vec::new(),
            additional_directory_layers: Vec::new(),
            permission_wait_timeout: None,
            disable_bypass_permissions: false,
            // 审批风险解释默认开启，只有配置显式关闭才停用。
            explainer_enabled: true,
            rule_layers: Vec::new(),
        }
    }
}

/// 某一层配置里的额外工作目录。
#[derive(Clone, Debug, PartialEq)]
pub struct AdditionalDirectoryLayer {
    /// 目录所在的配置来源。
    pub source: crate::contracts::permission::AdditionalDirectorySource,
    /// 这一层配置里的额外工作目录，都是绝对路径。
    pub directories: Vec<PathBuf>,
}

/// 读取权限相关配置的入口，对应配置模块按工作目录读取合并后的配置。
/// 默认实现 `SettingsPermissionReader` 通过配置模块的 SettingsProvider 读取；测试可以注入固定配置。
pub trait ReadPermissionSettings: Send + Sync {
    /// 读取指定工作目录的权限相关配置；没有工作目录时读取全局配置。
    fn read_permission_settings<'a>(
        &'a self,
        working_directory: Option<&'a std::path::Path>,
    ) -> PermissionFuture<'a, PermissionSettings>;
}

/// 读取会话工作目录的入口。
/// 读取会话工作目录的入口；默认实现 `SessionServiceDirectoryReader` 向会话模块查询。
pub trait ReadSessionDirectory: Send + Sync {
    /// 返回该会话的工作目录；查不到时返回 None。
    fn read_session_directory(&self, session_id: &str) -> PermissionFuture<'_, Option<PathBuf>>;
}

/// 会话权限模式的持久化入口，对应会话模块的元数据存储。
/// 默认实现 `SessionMetaPermissionModeStore` 通过会话模块的元数据接口保存和读取。
pub trait StoreSessionPermissionMode: Send + Sync {
    /// 读取会话保存的权限模式；没有记录时返回 None。
    fn load_permission_mode(&self, session_id: &str) -> PermissionFuture<'_, Option<String>>;
    /// 保存会话的权限模式。
    fn save_permission_mode(&self, session_id: &str, mode: &str) -> PermissionFuture<'_, ()>;
}

/// 权限插件的配置数据。
#[derive(Clone)]
pub struct PermissionConfig {
    /// 本次启动是否存在可以实时答复的调用方。
    /// 非交互式 CLI 运行没有，权限判断为询问时直接拒绝，不发起询问。
    pub interactive: bool,
    /// 派发 permission.evaluate.decision 事件的上下文；由插件装配时按 Cordis 上下文填入。
    /// 没有上下文时跳过改写，原始结论直接生效。
    pub decision_rewrite_context: Option<cordis_plugin_sdk::Context>,
    /// 派发 permission.plan_mode.exit 事件的上下文；由插件装配时按 Cordis 上下文填入。
    /// 没有上下文时退出 plan 模式直接放行。
    pub plan_mode_exit_context: Option<cordis_plugin_sdk::Context>,
    /// 这些策略缺失时必须报错。它不是执行白名单，其他已接入策略仍会参与判断。
    pub required_policies: Vec<String>,
    /// 工具运行时的授权范围：由装配方在挂载工具运行时后传入。
    /// 有它且工具运行时已挂载时，把进入和退出 plan 模式的两个工具登记到工具运行时。
    pub tool_scope: Option<tool_execution_contracts::ScopeKey>,
    /// 权限相关配置的读取入口。挂载了配置模块时自动使用它的服务读取；测试可以注入固定配置。
    pub settings_reader: Option<Arc<dyn ReadPermissionSettings>>,
    /// 会话工作目录读取入口；挂载了会话模块时自动使用。
    pub session_directory_reader: Option<Arc<dyn ReadSessionDirectory>>,
    /// 会话权限模式的持久化入口；挂载了会话模块时自动使用。
    pub mode_store: Option<Arc<dyn StoreSessionPermissionMode>>,
    /// 默认工作目录：会话模块没有挂载或查询不到时使用。
    pub default_working_directory: Option<PathBuf>,
    /// 备用的额外允许目录。挂载了配置模块时，额外目录在每次判断时从配置读取。
    pub additional_directories: Vec<PathBuf>,
    /// 会话级额外工作目录；挂载会话事件后由权限插件自己维护。
    pub session_additional_directories:
        Option<Arc<super::additional_directories::SessionAdditionalDirectories>>,
    /// 系统白名单需要的外部目录（配置根目录、内置 skills 目录）。
    pub whitelist_directories: super::check_system_permission_whitelist::SystemWhitelistDirectories,
    /// auto 模式使用的分类器；没有单独指定时默认用模型判断。
    pub auto_classifier: Option<Arc<dyn crate::permission_modes::AutoClassifier>>,
}
/// 默认按交互式启动处理：没有可以实时答复的调用方这件事，必须由宿主明确声明。
impl Default for PermissionConfig {
    fn default() -> Self {
        Self {
            interactive: true,
            decision_rewrite_context: None,
            plan_mode_exit_context: None,
            required_policies: Vec::new(),
            tool_scope: None,
            settings_reader: None,
            session_directory_reader: None,
            mode_store: None,
            default_working_directory: None,
            additional_directories: Vec::new(),
            session_additional_directories: None,
            whitelist_directories: Default::default(),
            auto_classifier: None,
        }
    }
}
impl fmt::Debug for PermissionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PermissionConfig")
            .field("interactive", &self.interactive)
            .field(
                "decision_rewrite_context",
                &self.decision_rewrite_context.is_some(),
            )
            .field(
                "plan_mode_exit_context",
                &self.plan_mode_exit_context.is_some(),
            )
            .field("required_policies", &self.required_policies)
            .field("settings_reader", &self.settings_reader.is_some())
            .field(
                "session_directory_reader",
                &self.session_directory_reader.is_some(),
            )
            .field("mode_store", &self.mode_store.is_some())
            .field("default_working_directory", &self.default_working_directory)
            .field("additional_directories", &self.additional_directories)
            .field(
                "session_additional_directories",
                &self.session_additional_directories.is_some(),
            )
            .field("whitelist_directories", &self.whitelist_directories)
            .field("auto_classifier", &self.auto_classifier.is_some())
            .finish()
    }
}
