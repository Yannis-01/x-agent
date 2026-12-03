//! 权限插件装配：发布会话权限服务、规则检查项和六种内置模式；waterfall 事件接入待确认。
use crate::permission_approval::publish_permission_events::rules_updated_event;
use crate::permission_evaluate::session_permission_adapters::{
    SessionMetaPermissionModeStore, SessionServiceDirectoryReader,
};
use crate::permission_evaluate::write_permission_settings::SettingsPermissionRuleWriter;
use crate::permission_evaluate::{PermissionConfig, SessionPermissionMode};
use crate::permission_modes::{
    AcceptEditsMode, AutoMode, BypassPermissionsMode, DefaultMode, DontAskMode, PlanMode,
};
use crate::permission_rules::{
    EditConfiguredPermissionRules, EvaluatePermissionRules, GetPermissionRuleMatcherWithDefaults,
    ManagePermissionRules, MemoryRuleStore,
    load_permission_rules::{
        load_builtin_permission_rules, load_configured_permission_rules,
        sync_configured_permission_rules,
    },
};
use configuration_and_feature_flags_contracts::services::{
    ConfigChanged, SettingsChange, SettingsProvider, SettingsWriter,
};
use context_management_contracts::session_management::service::session::session::SessionClosedEvent;
use context_management_contracts::session_management::service::session::session::SessionService;
use context_management_contracts::session_management::service::session::session_meta::SessionMetaService;
use context_management_contracts::session_management::session::session::events::SessionClosedPayload;
use cordis_plugin_sdk::{
    CallbackError, DispatchMode, EventRouting, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext,
};
use permission_approval_contracts::permission::{PermissionMode, PermissionPolicy};
use permission_approval_contracts::permission_rules::RuleManagement;
use permission_approval_contracts::services::permission::events::{
    PermissionModeChanged, PermissionModeChangedProperties, PermissionRulesUpdated, event_timestamp,
};
use permission_approval_contracts::services::permission::{
    CordisGetPermissionMode, CordisGetPermissionRuleMatcher, SessionPermissionModeService,
    extensions::{provide_mode, provide_policy},
};
use permission_approval_contracts::services::permission_rules::{
    EditPermissionRulesService, RuleManagementService,
};
use std::{convert::Infallible, sync::Arc};

/// 独立权限插件；当前发布会话权限服务、规则检查项和内置模式，事件入口尚未接入。
pub struct PermissionEvaluatePlugin;
impl Plugin for PermissionEvaluatePlugin {
    type Config = PermissionConfig;
    type Input = PermissionConfig;
    type PrepareError = Infallible;
    type ApplyError = std::io::Error;
    fn name(&self) -> &str {
        "codeagent.permission"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    /// 配置模块是可选依赖：挂载了就通过它读配置，没挂载就用插件自带的配置。
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        use configuration_and_feature_flags_contracts::services::{
            ConfigSchemaRegistry, SettingsProvider,
        };
        InjectSpec::none()
            .optional::<SettingsProvider>()
            .optional::<ConfigSchemaRegistry>()
            .optional::<SettingsWriter>()
            .optional::<SessionMetaService>()
            .optional::<SessionService>()
    }
    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 0. 配置模块已挂载时，登记权限模块使用的配置项，并通过它读取配置；未挂载时使用插件自带的配置。
        let mut config = config.clone();
        if let Ok(registry) = ctx
            .service_snapshot::<configuration_and_feature_flags_contracts::services::ConfigSchemaRegistry>()
        {
            // 登记权限模块用到的配置项；未登记的配置键不会出现在读取结果里。
            // TODO(配置插件接入)：登记失败目前没有日志出口，先忽略错误。
            let _ = registry.register_fields(
                crate::permission_evaluate::read_permission_settings::permission_field_registration(),
            );
        }
        let provider = ctx
            .service_snapshot::<SettingsProvider>()
            .ok()
            .map(|provider| (*provider).clone());
        let settings_writer = ctx
            .service_snapshot::<SettingsWriter>()
            .ok()
            .map(|writer| (*writer).clone());
        // 读写配置都可用时，提供规则增删查接口，供“始终允许”和外部管理使用。
        let rule_writer = match (provider.clone(), settings_writer) {
            (Some(provider), Some(writer)) => Some(Arc::new(SettingsPermissionRuleWriter::new(
                provider, writer,
            ))),
            _ => None,
        };
        if config.settings_reader.is_none()
            && let Some(provider) = provider
        {
            config.settings_reader = Some(Arc::new(
                crate::permission_evaluate::read_permission_settings::SettingsPermissionReader::new(
                    provider,
                ),
            ));
        }
        // 会话模块已挂载时，权限模式保存到会话元数据，工作目录向会话模块查询。
        if config.mode_store.is_none() && ctx.service_snapshot::<SessionMetaService>().is_ok() {
            config.mode_store = Some(Arc::new(SessionMetaPermissionModeStore::new(
                ctx.context().clone(),
            )));
        }
        if config.session_directory_reader.is_none()
            && ctx.service_snapshot::<SessionService>().is_ok()
        {
            config.session_directory_reader = Some(Arc::new(SessionServiceDirectoryReader::new(
                ctx.context().clone(),
            )));
        }
        // 没有指定默认工作目录时使用当前进程目录，保证读取配置、加载规则和会话查询用的是同一个目录，
        // 否则规则会写进一个会话查不到的作用域。
        let default_working_directory = config
            .default_working_directory
            .clone()
            .or_else(|| std::env::current_dir().ok());
        let config = &config;
        // 1. 会话权限状态：权限插件自己的内存记录。
        let modes = Arc::new(CordisGetPermissionMode(ctx.context().clone()));
        // 模式切换后发布 permission.mode_changed 事件。
        let mode_context = ctx.context().clone();
        let sessions = Arc::new(
            SessionPermissionMode::new(
                modes,
                config.settings_reader.clone(),
                config.mode_store.clone(),
                config.session_directory_reader.clone(),
                default_working_directory.clone(),
            )
            .with_mode_listener(Arc::new(move |snapshot| {
                let payload = PermissionModeChangedProperties {
                    timestamp: event_timestamp(),
                    session_id: snapshot.scope.session.clone(),
                    mode: snapshot.binding.mode_id.clone(),
                    available: true,
                    unavailable_reason: None,
                };
                if let Ok(dispatch) = mode_context.dispatch::<PermissionModeChanged>(
                    EventRouting::Broadcast,
                    payload,
                    DispatchMode::Emit,
                ) {
                    let _ = dispatch.emit_contained(|_| {});
                }
            })),
        );
        let session_records = sessions.clone();
        ctx.provide(Arc::new(SessionPermissionModeService::new(sessions)))
            .map_err(std::io::Error::other)?;
        // 2. 规则：作为一个可选检查项接入，启动时加载内置规则和配置里的规则。
        let matchers = Arc::new(GetPermissionRuleMatcherWithDefaults::new(Arc::new(
            CordisGetPermissionRuleMatcher(ctx.context().clone()),
        )));
        // 规则变化后发布 permission.rules_updated 事件。
        let rules_context = ctx.context().clone();
        let rules = Arc::new(
            ManagePermissionRules::new(Arc::new(MemoryRuleStore::default()), matchers)
                .with_notifications(Arc::new(move |_, _, rules| {
                    let payload = rules_updated_event(rules);
                    if let Ok(dispatch) = rules_context.dispatch::<PermissionRulesUpdated>(
                        EventRouting::Broadcast,
                        payload,
                        DispatchMode::Emit,
                    ) {
                        let _ = dispatch.emit_contained(|_| {});
                    }
                    Ok(())
                })),
        );
        load_builtin_permission_rules(&rules)
            .await
            .map_err(std::io::Error::other)?;
        // 启动时读取一次配置：加载其中的权限规则，并取得 bypass 模式的禁用设置。
        // TODO(配置插件接入)：配置变更事件（config.changed）接入后，在收到事件时重新加载规则。
        let mut settings = crate::permission_evaluate::config::PermissionSettings::default();
        if let Some(reader) = &config.settings_reader {
            // 配置读取失败不阻止插件启动：规则按空配置处理，默认模式回退 default。
            settings = reader
                .read_permission_settings(default_working_directory.as_deref())
                .await
                .unwrap_or_default();
        }
        load_configured_permission_rules(&rules, &settings, default_working_directory.as_deref())
            .await
            .map_err(std::io::Error::other)?;
        provide_policy(
            &ctx,
            Arc::new(EvaluatePermissionRules(rules.clone())) as Arc<dyn PermissionPolicy>,
        )
        .map_err(std::io::Error::other)?;
        // 规则管理服务使用同一个规则存储，供授权处理和外部管理使用。
        ctx.provide(Arc::new(RuleManagementService::new(
            rules.clone() as Arc<dyn RuleManagement>
        )))
        .map_err(std::io::Error::other)?;
        let bypass_disabled = Arc::new(std::sync::atomic::AtomicBool::new(
            settings.disable_bypass_permissions,
        ));
        // 3. 六种内置模式通过模式注册能力提供给 Cordis，编排按模式 ID 查找。
        let builtin_modes: Vec<Arc<dyn PermissionMode>> = vec![
            Arc::new(DefaultMode),
            Arc::new(PlanMode),
            Arc::new(AcceptEditsMode),
            Arc::new(BypassPermissionsMode::new(bypass_disabled.clone())),
            Arc::new(DontAskMode),
            Arc::new(AutoMode::new(config.auto_classifier.clone())),
        ];
        for mode in builtin_modes {
            provide_mode(&ctx, mode).map_err(std::io::Error::other)?;
        }
        // 规则增删查接口：配置模块可读写时提供。
        if let (Some(writer), Some(reader)) = (rule_writer, config.settings_reader.clone()) {
            ctx.provide(Arc::new(EditPermissionRulesService::new(Arc::new(
                EditConfiguredPermissionRules::new(
                    writer,
                    rules.clone(),
                    reader,
                    default_working_directory.clone(),
                ),
            ))))
            .map_err(std::io::Error::other)?;
        }
        // 配置变化后重新加载规则，并更新 bypass 的禁用设置。
        // TODO(配置变更范围)：项目配置按变更的项目目录重新加载；其他来源的配置对所有工作目录生效，
        // 目前只刷新默认工作目录，其他已打开工作目录的规则待补充刷新方式。
        if let Some(reader) = config.settings_reader.clone() {
            let rules = rules.clone();
            let bypass_disabled = bypass_disabled.clone();
            let default_directory = default_working_directory.clone();
            ctx.on::<ConfigChanged>(
                Listener::observer(move |_, change: SettingsChange| {
                    let (rules, reader, bypass_disabled) =
                        (rules.clone(), reader.clone(), bypass_disabled.clone());
                    let directory = change
                        .project_root
                        .clone()
                        .or_else(|| default_directory.clone());
                    async move {
                        if let Ok(settings) =
                            reader.read_permission_settings(directory.as_deref()).await
                        {
                            bypass_disabled.store(
                                settings.disable_bypass_permissions,
                                std::sync::atomic::Ordering::SeqCst,
                            );
                            let _ = sync_configured_permission_rules(
                                &rules,
                                &settings,
                                directory.as_deref(),
                            )
                            .await;
                        }
                        Ok::<(), CallbackError>(())
                    }
                })
                .options(ListenerOptions::global()),
            )
            .map_err(std::io::Error::other)?;
        }
        // 会话销毁后删除该会话的权限记录。
        ctx.on::<SessionClosedEvent>(
            Listener::observer(move |_, payload: SessionClosedPayload| {
                let session_records = session_records.clone();
                async move {
                    let _ = session_records
                        .remove_session_permission_modes(&payload.session_id.to_string())
                        .await;
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
        // TODO(权限解释接入)：设计稿 10-explain-permission 的 explain_permission 需要调用小模型生成解释，
        // 依赖模型服务的调用方式和 permissionExplainerEnabled 开关，确认后再实现。
        // TODO(plan 模式工具)：设计稿 14-plan-mode-tools 的 EnterPlanMode / ExitPlanMode 两个工具由权限模块实现，
        // 但要注册到工具模块的工具目录；工具模块的注册通道确认后再实现，模式切换本身已由会话权限模式服务提供。
        // TODO(权限事件接入)：等待上游提供真实 waterfall 事件类型、名称、参数和返回契约。
        // STUB(上游事件尚未确认，因此这里暂不注册监听器。)
        // TODO(权限请求映射)：确认 sessionId、可信身份、工具标识和参数如何映射到内部评估资料。
        // TODO(权限返回映射)：确认 Allow/Deny/Ask、业务错误及回调错误如何返回，是否继续事件链。
        // TODO(权限事件生命周期)：确认事件路由、监听范围，以及上游的超时和取消约定。
        // 契约明确后，在这里把事件转换为权限判断请求并调用 EvaluatePermission，再注册真实事件监听。
        Ok(())
    }
}
