//! `mount_context` 的装配顺序。`context-attachments` 把计量服务声明为可选依赖：
//! 没有声明时它拿不到计量服务，每次注入决策都记 `attachment_meter_unavailable`；
//! 计量服务晚于它发布时，框架会重启附件插件；宿主经运行上下文按请求解析当前实例。

use super::*;
use agent_runtime_contracts::execution_and_scheduling::{LoopPayload, RunId, UsageSummary};
use agent_runtime_contracts::services::execution_and_scheduling::events::LoopLifecycleWaterfall;
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopLifecycleHook, LoopLifecycleStage,
};
use core_contracts::{SessionId, TurnId};
use tracing::{
    Event, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{Layer, layer::Context, prelude::*, registry::Registry};

#[path = "request_log.rs"]
mod request_log;

/// 启动流程先挂设置插件再挂上下文插件栈：会话插件与自动压缩插件登记的是同一份设置字段，
/// 第二个组件登记时不能因为身份相同而被配置目录拒绝。
#[tokio::test]
async fn context_stack_starts_with_the_settings_plugin_mounted() {
    use codeagent_plugin_configuration_and_feature_flags::{
        SettingsPlugin, settings::SettingsPaths,
    };
    use configuration_and_feature_flags_contracts::services::SettingsProvider;

    let data_dir = tempfile::tempdir().unwrap();
    let settings_home = tempfile::tempdir().unwrap();
    let user_dir = settings_home.path().join("settings").join("user");
    std::fs::create_dir_all(&user_dir).unwrap();
    let mut runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    runtime
        .mount_service::<_, SettingsProvider>(
            SettingsPlugin,
            Some(SettingsPaths {
                home_dir: settings_home.path().join("settings"),
                user_dir,
                additional_dir: None,
            }),
        )
        .await
        .unwrap();

    mount_context(&mut runtime, &mut state, data_dir.path(), data_dir.path())
        .await
        .unwrap();
}

#[tokio::test]
async fn context_attachments_handle_is_absent_without_the_mounted_service() {
    let runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();
    state.bind_lifecycle_context(runtime.context());
    assert!(super::super::resolve_context_attachments(&state).is_none());
}

#[tokio::test]
async fn context_attachments_handle_is_resolved_through_the_lifecycle_context() {
    let data_dir = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();

    mount_context(&mut runtime, &mut state, data_dir.path(), data_dir.path())
        .await
        .unwrap();
    state.bind_lifecycle_context(runtime.context());

    let handle = super::super::resolve_context_attachments(&state)
        .expect("the context stack publishes the attachments service");
    let served = runtime
        .service::<ContextAttachmentsService>()
        .expect("the attachments service is published");
    assert!(
        Arc::ptr_eq(&handle, &served),
        "the host handle must be the attachments instance that assembles requests"
    );
}

/// 宿主挂载上下文插件栈后，响应式压缩与预备摘要两个插件的服务都可取到。
///
/// # Brief
/// 调用 `mount_context`，断言 `CompactReactiveService` 与 `CompactPrepareService` 均可取到。
#[tokio::test]
async fn mount_context_publishes_the_reactive_and_prepare_compaction_services() {
    use context_management_contracts::session_management::service::compact::{
        CompactPrepareService, CompactReactiveService,
    };

    let data_dir = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();

    mount_context(&mut runtime, &mut state, data_dir.path(), data_dir.path())
        .await
        .unwrap();

    assert!(
        runtime.service::<CompactReactiveService>().is_ok(),
        "the reactive compaction plugin must be mounted"
    );
    assert!(
        runtime.service::<CompactPrepareService>().is_ok(),
        "the prepared summary plugin must be mounted"
    );
}

/// 宿主挂载上下文插件栈后，区间压缩插件发布自己的服务，并登记消息 id 适配器。
///
/// # Brief
/// 调用 `mount_context`，断言 `CompactRangeService` 可取到；整机装配没有工具运行时，
/// 该用例只覆盖服务发布与消息适配器登记（工具注册路径见插件内单元测试与 TODO 台账）。
#[tokio::test]
async fn mount_context_publishes_the_range_compaction_service() {
    use context_management_contracts::session_management::service::compact::CompactRangeService;

    let data_dir = tempfile::tempdir().unwrap();
    let mut runtime = BuiltinRuntime::new();
    let mut state = ServerState::default();

    mount_context(&mut runtime, &mut state, data_dir.path(), data_dir.path())
        .await
        .unwrap();

    assert!(
        runtime.service::<CompactRangeService>().is_ok(),
        "the range compaction plugin must be mounted"
    );
}

const ATTACHMENTS_LOG_TARGET: &str = "codeagent_context_attachments";

/// 事件里固定消息字段 `message` 的文本。
#[derive(Default)]
struct MessageText(Option<String>);

impl Visit for MessageText {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.0 = Some(value.to_owned());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0 = Some(format!("{value:?}"));
        }
    }
}

/// 收集附件插件产生的日志消息，任意级别。
#[derive(Clone, Default)]
struct AttachmentLogs(Arc<std::sync::Mutex<Vec<String>>>);

impl<S: Subscriber> Layer<S> for AttachmentLogs {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        if event.metadata().target() == ATTACHMENTS_LOG_TARGET {
            let mut message = MessageText::default();
            event.record(&mut message);
            let Some(message) = message.0 else {
                return;
            };
            self.0.lock().unwrap().push(message);
        }
    }
}

#[test]
fn mounted_context_stack_resolves_the_token_meter_for_injection_decisions() {
    let logs = AttachmentLogs::default();
    // 线程局部的订阅者只覆盖当前线程：单线程运行时上的全部任务都在它的作用域内执行。
    tracing::subscriber::with_default(Registry::default().with(logs.clone()), || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let data_dir = tempfile::tempdir().unwrap();
                let mut runtime = BuiltinRuntime::new();
                let mut state = ServerState::default();
                mount_context(&mut runtime, &mut state, data_dir.path(), data_dir.path())
                    .await
                    .unwrap();

                // 轮次结束：真实的附件插件在它上面收集自留项，并为它们做注入决策。
                let hook = LoopLifecycleHook {
                    session_id: SessionId::from("meter-visible"),
                    run_id: RunId::new("run-test"),
                    turn_id: Some(TurnId::new("turn-test")),
                    stage: LoopLifecycleStage::AfterTurnEnd,
                    payload: LoopPayload::default(),
                    // 用量字段不在本用例的关注点内，给中性值。
                    run_usage: UsageSummary::default(),
                    turn_usage: None,
                };
                let payload = runtime
                    .context()
                    .waterfall::<LoopLifecycleWaterfall, _, _>(hook, |hook| async move {
                        Ok(hook.payload)
                    })
                    .await
                    .unwrap();
                drop(payload);
            });
    });

    let messages = logs.0.lock().unwrap().clone();
    assert!(
        messages
            .iter()
            .any(|message| message == "attachment_collected"),
        "the lifecycle dispatch must reach the attachments plugin: {messages:?}"
    );
    assert!(
        !messages
            .iter()
            .any(|message| message == "attachment_meter_unavailable"),
        "the mounted attachments plugin must resolve the token meter: {messages:?}"
    );
}

/// 进入只读恢复时业务插件已退役，工具运行时的句柄却还留在 `state` 里。只凭句柄判断会把
/// execution-plans 当成可以挂载，而它依赖的对话运行时此时同样不在。
#[tokio::test]
async fn execution_plans_are_skipped_when_only_a_retired_tool_runtime_handle_remains() {
    let mut runtime = BuiltinRuntime::new();
    let handle = super::tool_runtime::mount(&mut runtime).await.unwrap();
    super::tool_runtime::retire(&mut runtime).await.unwrap();
    assert!(
        runtime
            .service::<tool_execution_contracts::ToolRuntimeService>()
            .is_err(),
        "the tool runtime must be retired before the goal plugin is mounted"
    );

    super::mount_execution_plans(&mut runtime, std::path::Path::new("."), Some(&handle))
        .await
        .expect("a retired tool runtime is the same as an absent one");

    assert!(
        runtime
            .context()
            .get::<codeagent_plugin_execution_plans::goal::service::GoalServiceHandle>()
            .is_err(),
        "the goal service must not be published without the services it depends on"
    );
}
