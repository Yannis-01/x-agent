//! `session-archive` 的 Cordis 适配入口：装配 [`SessionArchive`]、发布 `SessionArchiveService`，
//! 并按配置启动定期清理。
//!
//! 服务类型由契约层 `context-management-contracts` 定义，本 crate 只负责生命周期：
//! `prepare` 生成运行输入 → `inject` 声明服务依赖 → `apply` 提供服务实例并启动清理任务；
//! 调用方只依赖契约层即可按 `SessionArchiveService::NAME` 解析，不需要依赖本插件。
//!
//! 依赖：`SessionService` 与 `SessionMetaTagService` 是必需的；`SessionMetaTitleService` 缺席时
//! 删除不等待标题生成。本插件不注册 HTTP 端点：删除会话的端点由会话插件注册，在请求时
//! 解析本插件发布的服务。
//!
//! 定期清理默认关闭：只有配置里显式给出 `cleanupPeriodDays` 才启用。`ConfigSchemaRegistry`
//! 在场时声明这个配置项，`SettingsProvider` 在场时按周期读取它；两者都缺席时清理始终关闭。

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::session::service::{
    SessionArchiveService, SessionMetaTagService, SessionMetaTitleService, SessionService,
};
use cordis_plugin_sdk::{
    InjectSpec, Plugin, PluginRunContext, ResourceError, Service, ServiceLookupError,
};

use crate::codeagent::session_archive::SessionArchive;
use crate::codeagent::session_archive::cleanup::{
    self, CLEANUP_INTERVAL, CLEANUP_PERIOD_KEY, CleanupPeriodSource, GlobalCleanupPeriod,
};

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_archive";

/// `session-archive` 的 Cordis 入口。
pub struct SessionArchivePlugin;

/// 插件配置。
#[derive(Clone, Debug, Default)]
pub struct SessionArchiveConfig {
    /// 定期清理的周期；为零时使用默认值（一天）。
    pub cleanup_interval: Duration,
}

/// `apply` 阶段的失败。
#[derive(Debug, thiserror::Error)]
pub enum SessionArchivePluginError {
    /// 必需服务在装配期间被撤回或不可解析。
    #[error("session archive dependency unavailable: {0}")]
    Lookup(#[from] ServiceLookupError),
    /// 服务发布失败。
    #[error("session archive resource registration failed: {0}")]
    Resource(#[from] ResourceError),
    /// 定期清理任务未能启动（运行代次已结束）。
    #[error("session archive cleanup task was not started: {0}")]
    Cleanup(String),
}

impl Plugin for SessionArchivePlugin {
    type Config = SessionArchiveConfig;
    type Input = SessionArchiveConfig;
    type PrepareError = Infallible;
    type ApplyError = SessionArchivePluginError;

    fn name(&self) -> &str {
        SessionArchiveService::NAME
    }

    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }

    fn inject(&self, _input: &Self::Input) -> InjectSpec {
        // 归档经标签服务写入；删除与会话查询经会话服务。标题服务可选：缺席时删除不等待标题
        // 生成。配置服务可选：缺席时清理配置读不出来，定期清理保持关闭。
        InjectSpec::none()
            .require::<SessionService>()
            .optional::<agent_runtime_contracts::services::execution_and_scheduling::AgentRecoveryService>()
            .optional::<super::session::SessionDirectoryLookup>()
            .require::<SessionMetaTagService>()
            .optional::<SessionMetaTitleService>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsProvider>()
    }

    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Self::Input,
    ) -> Result<(), SessionArchivePluginError> {
        let mut archive = SessionArchive::new(
            context.service_snapshot::<SessionService>()?,
            context.service_snapshot::<SessionMetaTagService>()?,
        );
        archive.recovery=context.service_snapshot::<agent_runtime_contracts::services::execution_and_scheduling::AgentRecoveryService>().ok();
        let archive = match context.service_snapshot::<super::session::SessionDirectoryLookup>() {
            Ok(owner) => archive.with_gate(owner.archive_gate()),
            Err(_) => archive,
        };
        // 标题服务可选：没有它时删除前不等待标题生成。
        let archive = match context.service_snapshot::<SessionMetaTitleService>() {
            Ok(titles) => archive.with_titles(titles),
            Err(_) => archive,
        };
        let archive = Arc::new(archive);
        context.provide(Arc::new(SessionArchiveService {
            api: Box::new((*archive).clone()),
        }))?;
        register_config_fields(&context);
        // 定期清理属于本插件的运行代次：代次结束时任务随之取消。
        let interval = if input.cleanup_interval.is_zero() {
            CLEANUP_INTERVAL
        } else {
            input.cleanup_interval
        };
        context
            .spawn_task(cleanup::run_periodic(
                (*archive).clone(),
                cleanup_period_source(&context),
                interval,
            ))
            .map_err(|error| SessionArchivePluginError::Cleanup(error.to_string()))?;
        Ok(())
    }
}

/// 声明 `cleanupPeriodDays`：注册表缺席时什么都不做，注册失败只记 warn（不阻止插件激活——
/// 定期清理只是保持关闭）。
fn register_config_fields(context: &PluginRunContext) {
    let Ok(registry) = context.service_snapshot::<ConfigSchemaRegistry>() else {
        agent_telemetry::event!(Debug, "session_archive_settings_registry_unavailable");
        tracing::debug!(
            target: LOG_TARGET,
            owner = cleanup::SETTINGS_OWNER,
            key = CLEANUP_PERIOD_KEY,
            "session_archive_settings_registry_unavailable"
        );
        return;
    };
    if cleanup::register_fields(&registry).is_err() {
        agent_telemetry::event!(Warn, "session_archive_settings_registration_failed");
        tracing::warn!(
            target: LOG_TARGET,
            owner = cleanup::SETTINGS_OWNER,
            key = CLEANUP_PERIOD_KEY,
            "error.type" = "settings_registration",
            "session_archive_settings_registration_failed"
        );
    }
}

/// 配置服务在场时经它读取保留天数；缺席时返回 `None`，定期清理保持关闭。
fn cleanup_period_source(context: &PluginRunContext) -> Option<Arc<dyn CleanupPeriodSource>> {
    match context.service_snapshot::<SettingsProvider>() {
        Ok(provider) => Some(Arc::new(GlobalCleanupPeriod::new((*provider).clone()))),
        Err(_) => {
            agent_telemetry::event!(Debug, "session_archive_settings_unavailable");
            tracing::debug!(
                target: LOG_TARGET,
                { "error.type" = "settings_read" },
                "session_archive_settings_unavailable"
            );
            None
        }
    }
}
