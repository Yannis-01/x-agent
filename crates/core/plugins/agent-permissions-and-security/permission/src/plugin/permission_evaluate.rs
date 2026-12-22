//! 权限插件装配：发布会话权限服务、规则检查项和六种内置模式，并监听工具执行前事件做权限判断。
use crate::contracts::permission::{ManageSessionPermissionMode, PermissionMode, PermissionPolicy};
use crate::contracts::permission_rules::RuleManagement;
use crate::contracts::services::permission::ListAvailablePermissionModesService;
use crate::contracts::services::permission::events::{
    PermissionRulesUpdated, PermissionSessionModeChanged, PermissionSessionModeChangedProperties,
    WorkingDirectoriesUpdated,
};
use crate::contracts::services::permission::{
    AdditionalDirectoriesService, CordisGetPermissionCheckRules, CordisGetPermissionMode,
    CordisGetPermissionRuleMatcher, SessionPermissionModeService,
    extensions::{provide_mode, provide_policy},
};
use crate::contracts::services::permission_rules::{
    EditPermissionRulesService, RuleManagementService,
};
use crate::permission_evaluate::EvaluatePermission;
use crate::permission_evaluate::ExemptToolRegistry;
use crate::permission_evaluate::handle_tool_execute_before::handle_tool_execute_before;
use crate::permission_evaluate::list_available_permission_modes::ListAvailablePermissionModesImpl;
use crate::permission_evaluate::session_mode_switch::{SessionModeQuerier, SessionModeSwitcher};
use crate::permission_evaluate::session_permission_adapters::{
    SessionMetaPermissionModeStore, SessionServiceDirectoryReader,
};
use crate::permission_evaluate::write_additional_directories::SettingsAdditionalDirectoryWriter;
use crate::permission_evaluate::write_permission_settings::SettingsPermissionRuleWriter;
use crate::permission_evaluate::{
    AdditionalDirectories, PermissionConfig, SessionAdditionalDirectories, SessionPermissionMode,
};
use crate::permission_modes::{
    AcceptEditsMode, AutoMode, BypassPermissionsMode, DefaultMode, DontAskMode, PlanMode,
};
use crate::permission_rules::SyncConfiguredPermissionRules;
use crate::permission_rules::publish_permission_events::rules_updated_event;
use crate::permission_rules::{
    EditAllPermissionRules, EditConfiguredPermissionRules, EditSessionPermissionRules,
    EvaluatePermissionRules, GetPermissionRuleMatcherWithDefaults, ManagePermissionRules,
    MemoryRuleStore, load_permission_rules::load_builtin_permission_rules,
};
use configuration_and_feature_flags_contracts::services::{
    ConfigChanged, SettingsChange, SettingsProvider, SettingsWriter,
};
use context_management_contracts::session::service::SessionMetaService;
use context_management_contracts::session::service::session::SessionService;
use context_management_contracts::session::service::session::events::SessionClosedEvent;
use context_management_contracts::session::service::session::events::SessionCreatedEvent;
use context_management_contracts::session::session::events::SessionClosedPayload;
use context_management_contracts::session::session::events::SessionCreatedPayload;
use context_management_contracts::{EventEnvelope, SessionEventEnvelope};
use cordis_plugin_sdk::{
    CallbackError, DispatchMode, EventRouting, InjectSpec, Listener, ListenerOptions, Plugin,
    PluginRunContext,
};
use core_contracts::SessionId;
use model_access_contracts::LlmRuntimeService;
use permission_contracts::{SessionPermissionModeQueryService, SessionPermissionModeSwitchService};
use std::{convert::Infallible, sync::Arc};

/// 发布一个通知事件；派发失败和监听器失败各记一条错误，并注明是哪个事件。
///
/// 只记录失败的类别。监听器的错误原文可能带有业务内容，不写进日志。
fn publish_event<E>(context: &cordis_plugin_sdk::Context, args: E::Args)
where
    E: cordis_plugin_sdk::Event<Output = ()>,
{
    let dispatch = match context.dispatch::<E>(EventRouting::Broadcast, args, DispatchMode::Emit) {
        Ok(dispatch) => dispatch,
        Err(_) => {
            agent_telemetry::event!(Error, "permission_event_publish_failed");
            tracing::error!(
                target: crate::LOG_TARGET,
                event = E::NAME,
                "error.type" = "dispatch_rejected",
                "permission_event_publish_failed"
            );
            return;
        }
    };
    if let Err(_) = dispatch.emit_contained(|_| {}) {
        agent_telemetry::event!(Error, "permission_event_publish_failed");
        tracing::error!(
            target: crate::LOG_TARGET,
            event = E::NAME,
            "error.type" = "listener_failed",
            "permission_event_publish_failed"
        );
    }
}
use tool_execution_contracts::services::tool_runtime::{ToolBeforeEvent, ToolBeforeRequest};

/// 独立权限插件：发布会话权限服务、规则检查项和内置模式，事件入口是工具运行时的 tool.execute.before。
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
            .optional::<core_runtime_services::LaunchContextService>()
            .optional::<SessionService>()
            .optional::<SessionMetaService>()
            .optional::<LlmRuntimeService>()
            .optional::<model_selection_contracts::services::ModelSelector>()
            // 工具运行时是可选依赖：挂载后登记 plan 模式的两个工具。
            .optional::<tool_execution_contracts::ToolRuntimeService>()
            .optional::<core_runtime_services::public_events::PublicEventMappingService>()
            // 额外工作目录经系统提示词段告诉模型：提示词服务缺席时只是不注册该段。
            .optional::<context_management_contracts::context::service::ContextPromptService>()
    }
    async fn apply(
        &self,
        ctx: PluginRunContext,
        config: &Self::Input,
    ) -> Result<(), Self::ApplyError> {
        // 0. 配置模块已挂载时，登记权限模块使用的配置项，并通过它读取配置；未挂载时使用插件自带的配置。
        let mut config = config.clone();
        // 启动方式由宿主在挂载业务插件前发布；没有发布时按交互式处理。
        config.interactive = core_runtime_services::launch_mode(&ctx).is_interactive();
        // 权限判断得出原始结论后，经 permission.evaluate.decision 事件交给其他插件改写。
        config.decision_rewrite_context = Some(ctx.context().clone());
        // 退出 plan 模式之前，经 permission.plan_mode.exit 事件让其他插件决定是否需要审批。
        config.plan_mode_exit_context = Some(ctx.context().clone());
        if let Ok(registry) = ctx
            .service_snapshot::<configuration_and_feature_flags_contracts::services::ConfigSchemaRegistry>()
        {
            // 登记权限模块用到的配置项；未登记的配置键不会出现在读取结果里。
            if let Err(_) = registry.register_fields(
                crate::permission_evaluate::read_permission_settings::permission_field_registration(),
            ) {
                agent_telemetry::event!(Error, "permission_config_fields_registration_failed");
                tracing::error!(
                    target: crate::LOG_TARGET,
                    "permission_config_fields_registration_failed"
                );
            }
        }
        let provider = ctx
            .service_snapshot::<SettingsProvider>()
            .ok()
            .map(|provider| (*provider).clone());
        let settings_writer = ctx
            .service_snapshot::<SettingsWriter>()
            .ok()
            .map(|writer| (*writer).clone());
        // 配置可读写时，额外工作目录可以持久化到用户级配置文件。
        let directory_writer = match (provider.clone(), settings_writer.clone()) {
            (Some(provider), Some(writer)) => Some(Arc::new(
                SettingsAdditionalDirectoryWriter::new(provider, writer),
            )),
            _ => None,
        };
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
        // 会话级额外工作目录由权限插件自己保存；创建会话时带入的目录随 session/created 事件转交。
        let session_directories = Arc::new(SessionAdditionalDirectories::default());
        config.session_additional_directories = Some(Arc::clone(&session_directories));
        // 会话模块已挂载时，权限模式保存到会话元数据，工作目录向会话模块查询。
        if config.mode_store.is_none()
            && ctx.service_snapshot::<SessionMetaService>().is_ok()
            && ctx.service_snapshot::<SessionService>().is_ok()
        {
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
        // 对话运行时可用时，为 auto 模式装配默认模型分类器。
        if config.auto_classifier.is_none() && ctx.service_snapshot::<LlmRuntimeService>().is_ok() {
            config.auto_classifier = Some(Arc::new(crate::permission_modes::ModelAutoClassifier::new(
                crate::permission_evaluate::complete_model_text::share(
                    crate::permission_evaluate::complete_model_text::ModelServiceTextCompletion::new(
                        ctx.context().clone(),
                    )
                    .with_role(core_contracts::ModelRole::Small),
                ),
            )));
        }
        let config = &config;
        // 传输适配器在场时登记权限事实的公开投影；适配器缺席不影响权限服务本身。
        if let Ok(registry) = ctx
            .service_snapshot::<core_runtime_services::public_events::PublicEventMappingService>()
        {
            super::public_events::register(&ctx, &registry)?;
        }
        // 1. 会话权限状态：权限插件自己的内存记录。
        let modes = Arc::new(CordisGetPermissionMode(ctx.context().clone()));
        let modes_for_modes = modes.clone();
        // 模式切换后发布 permission/session.mode_changed 事件。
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
                let payload = PermissionSessionModeChangedProperties {
                    mode: snapshot.binding.mode_id.clone(),
                    revision: snapshot.revision,
                };
                let event = crate::event_envelope::envelope::<PermissionSessionModeChanged>(
                    Some(&snapshot.session_id),
                    None,
                    payload,
                );
                agent_telemetry::event!(
                    Info,
                    "permission_mode_changed",
                    session_id = &snapshot.session_id,
                );
                tracing::info!(
                    target: crate::LOG_TARGET,
                    session_id = %snapshot.session_id,
                    mode_id = crate::diagnostic_id(&snapshot.binding.mode_id),
                    revision = snapshot.revision,
                    "permission_mode_changed"
                );
                publish_event::<PermissionSessionModeChanged>(&mode_context, event);
            })),
        );
        let session_records = sessions.clone();
        let shared_sessions = sessions.clone();
        // 其他插件经共享契约切换和查询会话权限模式：这里发布只依赖契约的服务槽。
        let switcher = Arc::new(SessionModeSwitcher(Arc::clone(&sessions)));
        ctx.provide(Arc::new(SessionPermissionModeSwitchService::new(switcher)))
            .map_err(std::io::Error::other)?;
        let querier = Arc::new(SessionModeQuerier(Arc::clone(&sessions)));
        ctx.provide(Arc::new(SessionPermissionModeQueryService::new(querier)))
            .map_err(std::io::Error::other)?;
        ctx.provide(Arc::new(SessionPermissionModeService::new(sessions)))
            .map_err(std::io::Error::other)?;
        // 2. 规则：作为一个可选检查项接入，启动时加载内置规则和配置里的规则。
        let matchers = Arc::new(GetPermissionRuleMatcherWithDefaults::new(Arc::new(
            CordisGetPermissionRuleMatcher(ctx.context().clone()),
        )));
        // 规则变化后发布 permission/rules.updated 事件。
        let rules_context = ctx.context().clone();
        let rules = Arc::new(
            ManagePermissionRules::new(Arc::new(MemoryRuleStore::default()), matchers)
                .with_notifications(Arc::new(move |scope, revision, rules| {
                    // 进程级规则变更（无会话也无工作区）没有对外接收者：保持旧投影的静默语义。
                    if scope.session.is_empty()
                        && scope.workspace.as_deref().unwrap_or_default().is_empty()
                    {
                        return Ok(());
                    }
                    let payload = rules_updated_event(revision, rules);
                    // 会话级规则归属会话；目录级规则没有会话，归属写在目录上。
                    let event = crate::event_envelope::envelope::<PermissionRulesUpdated>(
                        Some(&scope.session),
                        scope.workspace.as_deref(),
                        payload,
                    );
                    agent_telemetry::event!(
                        Info,
                        "permission_rules_updated",
                        session_id = scope.session.as_str(),
                    );
                    tracing::info!(
                        target: crate::LOG_TARGET,
                        session_id = scope.session.as_str(),
                        revision,
                        rule_count = rules.len(),
                        "permission_rules_updated"
                    );
                    publish_event::<PermissionRulesUpdated>(&rules_context, event);
                    Ok(())
                })),
        );
        load_builtin_permission_rules(&rules)
            .await
            .map_err(std::io::Error::other)?;
        // bypass 模式的禁用设置：每次读取配置时更新。
        let bypass_disabled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // 规则加载器：启动时加载默认工作目录的配置规则；其他工作目录在第一次参与判断时加载；
        // 配置变化后，全局来源刷新所有已加载的工作目录，项目来源只刷新该项目的目录。
        let rule_sync = config.settings_reader.clone().map(|reader| {
            Arc::new(SyncConfiguredPermissionRules::new(
                rules.clone(),
                reader,
                bypass_disabled.clone(),
            ))
        });
        if let Some(rule_sync) = &rule_sync {
            let directory = default_working_directory
                .as_deref()
                .and_then(|directory| directory.to_str())
                .unwrap_or_default();
            // 配置读取失败不阻止插件启动：该目录的规则为空，下次判断时会重新加载。
            if let Err(_) = rule_sync.load_directory(directory.to_owned()).await {
                agent_telemetry::event!(Error, "permission_rules_initial_load_failed");
                tracing::error!(
                    target: crate::LOG_TARGET,
                    "permission_rules_initial_load_failed"
                );
            }
        }
        // 规则检查项：会话的工作目录第一次参与判断时，先加载该目录配置里的规则。
        let policy = match &rule_sync {
            Some(rule_sync) => {
                let rule_sync = rule_sync.clone();
                EvaluatePermissionRules::new(rules.clone()).with_load_directory(Arc::new(
                    move |directory| rule_sync.clone().load_directory(directory),
                ))
            }
            None => EvaluatePermissionRules::new(rules.clone()),
        };
        provide_policy(&ctx, Arc::new(policy) as Arc<dyn PermissionPolicy>)
            .map_err(std::io::Error::other)?;
        // 规则管理服务使用同一个规则存储，供授权处理和外部管理使用。
        ctx.provide(Arc::new(RuleManagementService::new(
            rules.clone() as Arc<dyn RuleManagement>
        )))
        .map_err(std::io::Error::other)?;
        // 运行级规则登记：技能或命令声明的工具规则按会话和运行隔离，运行结束后删除。
        ctx.provide(Arc::new(
            permission_contracts::RunPermissionRulesService::new(Arc::new(
                crate::permission_rules::ApplyRunRules::new(
                    rules.clone() as Arc<dyn RuleManagement>
                ),
            )),
        ))
        .map_err(std::io::Error::other)?;
        // 3. 六种内置模式通过模式注册能力提供给 Cordis，编排按模式 ID 查找。
        let builtin_modes: Vec<Arc<dyn PermissionMode>> = vec![
            Arc::new(DefaultMode),
            Arc::new(PlanMode),
            Arc::new(AcceptEditsMode),
            Arc::new(BypassPermissionsMode::new(bypass_disabled.clone())),
            Arc::new(DontAskMode),
            Arc::new(
                AutoMode::new(config.auto_classifier.clone()).with_interactive(config.interactive),
            ),
        ];
        for mode in builtin_modes {
            provide_mode(&ctx, mode).map_err(std::io::Error::other)?;
        }
        // 规则查询、新增和删除接口：配置模块可读写时提供。
        // 配置来源的规则写入配置文件；会话来源的规则只写内存，使用同一个规则存储，判断时直接取用。
        if let (Some(writer), Some(rule_sync)) = (rule_writer.clone(), rule_sync.clone()) {
            let configured = Arc::new(EditConfiguredPermissionRules::new(
                writer,
                rule_sync,
                default_working_directory.clone(),
            ));
            let sessions = Arc::new(EditSessionPermissionRules::new(
                rules.clone() as Arc<dyn RuleManagement>
            ));
            let edit_all = Arc::new(EditAllPermissionRules::new(configured, sessions));
            ctx.provide(Arc::new(EditPermissionRulesService::new(edit_all.clone())))
                .map_err(std::io::Error::other)?;
            ctx.provide(Arc::new(
                permission_contracts::PermissionUpdatesApplierService::new(Arc::new(
                    crate::permission_updates::PermissionUpdatesApplier::new(
                        edit_all,
                        shared_sessions.clone(),
                        directory_writer.clone(),
                        rule_writer.clone(),
                    ),
                )),
            ))
            .map_err(std::io::Error::other)?;
        }
        // 可用权限模式查询接口。
        ctx.provide(Arc::new(ListAvailablePermissionModesService::new(
            Arc::new(ListAvailablePermissionModesImpl::new(
                shared_sessions.clone(),
                modes_for_modes.clone(),
            )),
        )))
        .map_err(std::io::Error::other)?;
        // 配置变化后刷新规则和 bypass 的禁用设置。
        if let Some(rule_sync) = rule_sync {
            ctx.on::<ConfigChanged>(
                Listener::observer(move |_, change: SettingsChange| {
                    let rule_sync = rule_sync.clone();
                    async move {
                        if let Err(_) = rule_sync.reload_changed_settings(&change).await {
                            agent_telemetry::event!(Error, "permission_rules_reload_failed");
                            tracing::error!(
                                target: crate::LOG_TARGET,
                                "permission_rules_reload_failed"
                            );
                        }
                        Ok::<(), CallbackError>(())
                    }
                })
                .options(ListenerOptions::global()),
            )
            .map_err(std::io::Error::other)?;
        }
        // 创建会话时指定的权限模式随 session-management/session/created 的请求参数转交；记为该会话的初始模式，
        // 权限模块建立该会话的记录时使用它。
        let creation_records = session_records.clone();
        ctx.on::<SessionCreatedEvent>(Listener::observer_sync(
            move |_, envelope: EventEnvelope<SessionCreatedPayload>| {
                let session_id = envelope.session_id();
                let payload = envelope.properties;
                let explicit = payload
                    .params
                    // 键名与接口契约一致，是 `permission_mode`；`permissionMode` 是早期接口和命令行
                    // 使用的键名，继续兼容。
                    .get("permission_mode")
                    .or_else(|| payload.params.get("permissionMode"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                // 分叉或子会话没有携带显式模式时，沿用父会话当前生效的模式。
                let mode = explicit.or_else(|| {
                    payload
                        .parent_session_id
                        .as_ref()
                        .and_then(|parent| {
                            creation_records.find_session_permission_mode(parent.as_str())
                        })
                        .map(|snapshot| snapshot.binding.mode_id)
                });
                // 不落盘的派生会话没有转录，也没有可写的会话元数据：权限状态只保存在内存。
                let in_memory = payload
                    .params
                    .get("disablePersistence")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                if in_memory {
                    creation_records
                        .set_in_memory_session(&session_id.to_string(), mode.as_deref());
                } else if let Some(mode) = mode {
                    creation_records.set_initial_mode(&session_id.to_string(), &mode);
                }
                Ok(())
            },
        ))
        .map_err(std::io::Error::other)?;
        // 创建会话时带入的额外工作目录只对该会话生效；没有带入时继承父会话的会话级目录。
        // 父会话优先取请求参数里的 parentId，取不到时向会话模块查询。
        let created_directories = Arc::clone(&session_directories);
        let directory_sessions = ctx
            .get::<SessionService>()
            .ok()
            .map(|service| Arc::clone(service.trace(ctx.context().clone()).original()));
        ctx.on::<SessionCreatedEvent>(Listener::observer(
            move |_, envelope: EventEnvelope<SessionCreatedPayload>| {
                let created_directories = created_directories.clone();
                let directory_sessions = directory_sessions.clone();
                async move {
                    let session_id = envelope.session_id().to_string();
                    let payload = envelope.properties;
                    let directories: Vec<std::path::PathBuf> = payload
                        .params
                        .get("additionalDirectories")
                        .and_then(serde_json::Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| item.as_str())
                                .map(std::path::PathBuf::from)
                                .collect()
                        })
                        .unwrap_or_default();
                    if !directories.is_empty() {
                        created_directories.set(&session_id, directories);
                        return Ok::<(), CallbackError>(());
                    }
                    let parent = match payload
                        .params
                        .get("parentId")
                        .and_then(serde_json::Value::as_str)
                        .filter(|parent| !parent.trim().is_empty())
                        .map(str::to_owned)
                    {
                        Some(parent) => Some(parent),
                        None => match &directory_sessions {
                            Some(service) => service
                                .api
                                .get_session(&SessionId::from(session_id.clone()))
                                .await
                                .ok()
                                .and_then(|session| {
                                    session.info.parent_id.map(|id| id.to_string())
                                }),
                            None => None,
                        },
                    };
                    if let Some(parent) = parent {
                        created_directories.inherit(&session_id, &parent);
                    } else {
                        created_directories.set(&session_id, Vec::new());
                    }
                    Ok::<(), CallbackError>(())
                }
            },
        ))
        .map_err(std::io::Error::other)?;
        // 额外工作目录的查询、添加和删除接口；目录变化后发布 working_directories.updated 事件。
        let directories_context = ctx.context().clone();
        ctx.provide(Arc::new(AdditionalDirectoriesService::new(Arc::new(
            AdditionalDirectories::new(
                Arc::clone(&session_directories),
                config.settings_reader.clone(),
                config.session_directory_reader.clone(),
                directory_writer,
                config.default_working_directory.clone(),
            )
            .with_notifications(Arc::new(move |session_id, properties| {
                let event = crate::event_envelope::envelope::<WorkingDirectoriesUpdated>(
                    Some(session_id),
                    None,
                    properties,
                );
                agent_telemetry::event!(
                    Info,
                    "working_directories_updated",
                    session_id = &session_id,
                );
                tracing::info!(
                    target: crate::LOG_TARGET,
                    session_id,
                    "working_directories_updated"
                );
                publish_event::<WorkingDirectoriesUpdated>(&directories_context, event);
            })),
        ))))
        .map_err(std::io::Error::other)?;
        // 会话销毁后删除该会话的权限记录、会话级规则和会话级额外工作目录。
        let session_rules = rules.clone();
        let closed_directories = Arc::clone(&session_directories);
        ctx.on::<SessionClosedEvent>(
            Listener::observer(move |_, envelope: EventEnvelope<SessionClosedPayload>| {
                let session_records = session_records.clone();
                let session_rules = session_rules.clone();
                let closed_directories = closed_directories.clone();
                async move {
                    let session_id = envelope.session_id().to_string();
                    closed_directories.remove_session(&session_id);
                    if let Err(_) = session_records
                        .remove_session_permission_modes(session_id.clone())
                        .await
                    {
                        agent_telemetry::event!(
                            Error,
                            "permission_session_modes_cleanup_failed",
                            session_id = session_id.as_str(),
                        );
                        tracing::error!(
                            target: crate::LOG_TARGET,
                            session_id = session_id.as_str(),
                            "permission_session_modes_cleanup_failed"
                        );
                    }
                    if let Err(_) = session_rules.remove_session_rules(&session_id).await {
                        agent_telemetry::event!(
                            Error,
                            "permission_session_rules_cleanup_failed",
                            session_id = session_id.as_str(),
                        );
                        tracing::error!(
                            target: crate::LOG_TARGET,
                            session_id = session_id.as_str(),
                            "permission_session_rules_cleanup_failed"
                        );
                    }
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
        // 运行结束后删除这次运行的规则，之后同会话的运行不再受它影响。
        let completed_rules = rules.clone();
        ctx.on::<agent_runtime_contracts::services::execution_and_scheduling::events::AgentCompletedEvent>(
            Listener::<agent_runtime_contracts::services::execution_and_scheduling::events::AgentCompletedEvent>::observer(move |_, envelope| {
                let rules = completed_rules.clone();
                let session = envelope.properties.identity.session_id.to_string();
                let run = envelope.properties.run_id.to_string();
                async move {
                    if let Err(_) = rules.remove_run_rules(&session, &run).await {
                        agent_telemetry::event!(
                            Error,
                            "permission_run_rules_cleanup_failed",
                            session_id = session.as_str(),
                        );
                        tracing::error!(
                            target: crate::LOG_TARGET,
                            session_id = session.as_str(),
                            "permission_run_rules_cleanup_failed"
                        );
                    }
                    Ok::<(), CallbackError>(())
                }
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
        // plan 模式的两个工具 EnterPlanMode / ExitPlanMode 由权限插件提供，不需要审批。
        // 工具运行时已挂载并且装配方传入了它的授权范围时，把两个工具登记到工具运行时；
        // 两个工具和权限判断使用同一个会话权限状态对象。
        if let (Ok(runtime), Some(scope)) = (
            ctx.service_snapshot::<tool_execution_contracts::ToolRuntimeService>(),
            config.tool_scope.clone(),
        ) {
            let plan_tools = crate::permission_evaluate::plan_mode_tools::PlanModeTools::new(
                shared_sessions.clone(),
            );
            crate::permission_evaluate::plan_mode_tools::register(
                &ctx,
                &runtime,
                &scope,
                &plan_tools,
            )
            .map_err(std::io::Error::other)?;
        }
        // 监听工具运行时的 tool.execute.before：每次工具调用执行前做一次权限判断。
        // 判断为允许或拒绝时直接给出结论；判断为询问时交给工具运行时发起 tool.execute.ask，
        // 由审批插件等待用户回复。
        let exempt_tools = Arc::new(ExemptToolRegistry::new());
        ctx.provide(Arc::new(
            permission_contracts::PermissionExemptToolsService::new(exempt_tools.clone()),
        ))
        .map_err(std::io::Error::other)?;
        let engine = Arc::new(
            EvaluatePermission::new(
                Arc::new(CordisGetPermissionMode(ctx.context().clone())),
                Arc::new(CordisGetPermissionCheckRules(ctx.context().clone())),
                // 权限判断、可用模式查询和对外服务使用同一个会话权限状态对象。
                shared_sessions.clone(),
                config.clone(),
            )
            .with_exempt_tools(exempt_tools),
        );
        // 额外工作目录由本领域注册系统提示词段注入内容：组装器不再接收目录清单。
        // 段落与权限判断共用同一个编排器，模型看到的目录就是判断时放行的目录。
        crate::prompt_section::register(&ctx, Arc::clone(&engine))?;
        // 其他插件经共享契约查询会话在沙箱里的目录范围：工作目录、额外目录和
        // 带路径的允许规则写明的目录。
        let directory_scope = Arc::new(
            crate::permission_evaluate::session_directory_scope::DirectoryScopeQuerier::new(
                Arc::clone(&engine),
                Arc::clone(&rules),
            ),
        );
        ctx.provide(Arc::new(
            permission_contracts::directory_scope::SessionDirectoryScopeService::new(
                directory_scope,
            ),
        ))
        .map_err(std::io::Error::other)?;

        // The approval may outlive a policy change. Re-evaluate the frozen call
        // without re-running other plugins' before hooks or creating a second ask.
        let authority = engine.clone();
        ctx.on::<tool_execution_contracts::ToolAskEvent>(
            Listener::around(
                move |_, request: tool_execution_contracts::ToolAskRequest, next| {
                    use crate::permission_evaluate::handle_tool_execute_before::{
                        pre_tool_decision, tool_call_from_policy,
                    };
                    use tool_execution_contracts::{AskResolution, PreToolDecision};
                    let engine = authority.clone();
                    let call = tool_call_from_policy(request.input().execution());
                    let approved_reasons = request.input().reasons().to_vec();
                    let exempt = crate::permission_evaluate::handle_tool_execute_before::is_exempt_from_permission(
                        call.tool_name.as_str(),
                    ) || engine.is_tool_exempt(
                        request.input().execution().registration().source(),
                        call.tool_name.as_str(),
                    );
                    Box::pin(async move {
                        let resolution = next.run(request).await?;
                        if !matches!(resolution, AskResolution::Allow) {
                            return Ok(resolution);
                        }
                        // plan 模式工具和问答工具的询问不来自普通权限判断（例如退出 plan 模式
                        // 来自拦截事件），批准后不做权限重校验，否则 plan 模式对写操作的拒绝
                        // 会覆盖用户刚刚给出的批准。
                        if exempt {
                            return Ok(resolution);
                        }
                        let Ok(current) = engine.evaluate_permission(call).await else {
                            return Ok(AskResolution::Unavailable);
                        };
                        Ok(match pre_tool_decision(&current) {
                            PreToolDecision::Allow => resolution,
                            PreToolDecision::Ask { reason }
                                if approved_reasons.iter().any(|entry| {
                                    entry == &reason || entry.lines().any(|r| r == reason)
                                }) =>
                            {
                                resolution
                            }
                            PreToolDecision::Deny { reason, .. } => {
                                AskResolution::Rejected { reason }
                            }
                            PreToolDecision::Ask { .. } => AskResolution::Rejected {
                                reason: "审批等待期间权限已变更，请重新发起操作".into(),
                            },
                            // 权限层自身不会产生 Deferred；该分支仅保持契约穷尽，
                            // 并按不可确认处理，避免把推迟误报成拒绝。
                            PreToolDecision::Deferred { .. } => AskResolution::Unavailable,
                        })
                    })
                },
            )
            .options(ListenerOptions::global().prepend()),
        )
        .map_err(std::io::Error::other)?;
        ctx.on::<ToolBeforeEvent>(
            Listener::around(move |_, request: ToolBeforeRequest, next| {
                let engine = engine.clone();
                Box::pin(async move {
                    // 这个事件是公共的，其他插件也可能监听。先给出权限判断，再让后面的监听继续执行，
                    // 最后取其中更严格的结论，避免跳过别人的拒绝或询问。
                    let own = handle_tool_execute_before(&engine, request.input())
                        .await
                        .map_err(CallbackError::with_source)?;
                    let downstream = next.run(request).await?;
                    Ok(
                        crate::permission_evaluate::handle_tool_execute_before::stricter(
                            own, downstream,
                        ),
                    )
                })
            })
            .options(ListenerOptions::global()),
        )
        .map_err(std::io::Error::other)?;
        // 工具事件里的会话 ID、调用主体、工具名和入参在 handle_tool_execute_before 里转换成权限判断请求。

        // TODO(权限事件生命周期)：上游的超时和取消约定确认后，在判断过程中响应工具调用的取消。
        Ok(())
    }
}
