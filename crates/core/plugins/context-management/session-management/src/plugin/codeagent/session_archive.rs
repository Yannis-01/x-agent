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
use std::sync::{Arc, Weak};
use std::time::Duration;

use configuration_and_feature_flags_contracts::services::{ConfigSchemaRegistry, SettingsProvider};
use context_management_contracts::session::service::{
    SessionArchiveService, SessionMetaTagService, SessionMetaTitleService, SessionService,
};
use cordis_plugin_sdk::{
    Event, EventRouting, InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext,
    ResourceError, Service, ServiceLookupError,
};

use crate::codeagent::session_archive::SessionArchive;
use crate::codeagent::session_archive::cleanup::{
    self, CLEANUP_INTERVAL, CLEANUP_PERIOD_KEY, CleanupPeriodSource, GlobalCleanupPeriod,
};
use crate::codeagent::session_gate::ArchiveGate;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session_archive";

/// `session-archive` 的 Cordis 入口。
pub struct SessionArchivePlugin;

/// 归档组件挂载时只接收与其 SessionService 同一代次的清理门闩。
struct ArchiveGateQuery;

impl Event for ArchiveGateQuery {
    const NAME: &'static str = "session-management/session/archive-gate";
    type Args = Weak<SessionService>;
    type Output = ArchiveGate;
}

pub(super) fn bind_archive_gate(
    ctx: &PluginRunContext,
    sessions: &Arc<SessionService>,
    gate: ArchiveGate,
) -> Result<(), ResourceError> {
    let owner = Arc::downgrade(sessions);
    ctx.on(
        Listener::<ArchiveGateQuery>::responder_sync(move |_, sessions| {
            Ok(owner.ptr_eq(&sessions).then(|| gate.clone()))
        })
        .options(ListenerOptions::global()),
    )?;
    Ok(())
}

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
    #[error("session archive gate query failed: {0}")]
    GateQuery(String),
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
        let sessions = context.service_snapshot::<SessionService>()?;
        let gate = context
            .context()
            .query_sync_with::<ArchiveGateQuery>(
                EventRouting::GlobalOnly,
                Arc::downgrade(&sessions),
                |_| true,
            )
            .map_err(|err| SessionArchivePluginError::GateQuery(err.to_string()))?;
        let mut archive = SessionArchive::new(
            sessions,
            context.service_snapshot::<SessionMetaTagService>()?,
        );
        archive.recovery=context.service_snapshot::<agent_runtime_contracts::services::execution_and_scheduling::AgentRecoveryService>().ok();
        if let Some(gate) = gate {
            archive = archive.with_gate(gate);
        }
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
        tracing::debug!(
            target: LOG_TARGET,
            owner = cleanup::SETTINGS_OWNER,
            key = CLEANUP_PERIOD_KEY,
            "session_archive_settings_registry_unavailable"
        );
        return;
    };
    if let Err(error) = cleanup::register_fields(&registry) {
        tracing::warn!(
            target: LOG_TARGET,
            owner = cleanup::SETTINGS_OWNER,
            key = CLEANUP_PERIOD_KEY,
            error = ?error,
            "session_archive_settings_registration_failed"
        );
    }
}

/// 配置服务在场时经它读取保留天数；缺席时返回 `None`，定期清理保持关闭。
fn cleanup_period_source(context: &PluginRunContext) -> Option<Arc<dyn CleanupPeriodSource>> {
    match context.service_snapshot::<SettingsProvider>() {
        Ok(provider) => Some(Arc::new(GlobalCleanupPeriod::new((*provider).clone()))),
        Err(error) => {
            tracing::debug!(
                target: LOG_TARGET,
                error = %error,
                "session_archive_settings_unavailable"
            );
            None
        }
    }
}
