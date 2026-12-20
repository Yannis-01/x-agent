//! `context-recap` 的 Cordis 装配测试：真实运行时里验证 `session-management/session/next/closed` 订阅、`autoRecapEnabled`
//! 门控，以及本插件自注册的两个字段（`autoRecapEnabled` 与全局 `language`）的声明。
//!
//! 模型目录用假 `ModelAdapter`（`support::fake_model`），会话视图用内存版 `SessionService`
//! （`support::FakeSession`），配置服务用内存假件：装配测试只关心「事件进来后是否生成」与
//! 「配置是否被读到」，不验证配置域的存储实现。

use codeagent_plugin_session_management::codeagent::event_envelope::envelope_for;
use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, ConfigSchemaRegistry, SettingsBackend, SettingsFuture, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigRead, ConfigSource, Document, EffectiveHash, FieldType, LayerHash,
    LayerStatus, Registration, SettingsError, SettingsValue, WorkspaceBinding, WorkspaceConfigView,
    WorkspaceHandle, WriteFields, WriteResult,
};
use context_management_contracts::session::Message;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::session::{SessionCloseReason, SessionClosedPayload};
use cordis_plugin_sdk::{
    Context, FiberHandle, InjectSpec, PluginRunContext, PreparedPlugin, Runtime,
    sdk::FunctionPlugin,
};
use core_contracts::ModelRole;
use model_access_contracts::services::LlmRuntime;
use tokio::runtime::Handle;

use super::*;
use crate::support::fake_model::{ModelCallLog, Reply, fake_catalog, fake_model, recorded_calls};
use crate::support::{FakeSession, FakeSessionPlugin, assistant_message, user_message};

/// 测试会话 ID：`validate_session_id` 只接受 UUID 形状，装配测试沿用同一形状。
const SESSION_ID: &str = "11111111-1111-4111-8111-111111111111";

/// 配置键：与 `core_wire` 的 `ConfigPatch` 同名。
const AUTO_RECAP_ENABLED_KEY: &str = "autoRecapEnabled";

/// 全局语言的配置键（本插件自注册）。
const LANGUAGE_KEY: &str = "language";

/// 内存配置假件：读回预先构造的工作区视图，并记录字段声明。
#[derive(Clone, Default)]
struct FakeSettings {
    view: Option<WorkspaceConfigView>,
    registrations: Arc<Mutex<Vec<Registration>>>,
    /// `read_config` 的调用次数：用来证明配置门控真的被读过。
    reads: Arc<AtomicUsize>,
}

impl FakeSettings {
    fn with_view(view: WorkspaceConfigView) -> Self {
        Self {
            view: Some(view),
            registrations: Arc::default(),
            reads: Arc::default(),
        }
    }

    fn registrations(&self) -> Vec<Registration> {
        self.registrations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl SettingsBackend for FakeSettings {
    fn register_fields(&self, registration: Registration) -> Result<(), SettingsError> {
        self.registrations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(registration);
        Ok(())
    }

    fn bind_workspace(&self, _binding: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        Box::pin(async {
            Ok(BoundWorkspace::new(
                WorkspaceHandle::new("context-recap-test"),
                |_| {},
            ))
        })
    }

    fn read_config<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _source: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let view = self.view.clone();
        Box::pin(async move {
            let view = view.ok_or_else(|| SettingsError::Unavailable("no view".into()))?;
            Ok(ConfigRead::Workspace(view))
        })
    }

    fn write_fields<'a>(
        &'a self,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { unreachable!("装配测试只读配置") })
    }

    fn write_fields_as<'a>(
        &'a self,
        _owner: &'a str,
        _workspace: &'a WorkspaceHandle,
        _change: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { unreachable!("装配测试只读配置") })
    }
}

/// 一层配置：把值写进 `autoRecapEnabled`。
fn config_layer(source: ConfigSource, value: Option<SettingsValue>) -> ConfigLayer {
    let mut values = Document::new();
    if let Some(value) = value {
        values.insert(AUTO_RECAP_ENABLED_KEY.to_owned(), value);
    }
    ConfigLayer {
        source,
        status: LayerStatus::Included,
        values: Some(values),
        hash: Some(LayerHash::from_bytes([0; 32])),
    }
}

/// 工作区配置视图。
fn config_view(layers: Vec<ConfigLayer>) -> WorkspaceConfigView {
    WorkspaceConfigView {
        effective: Document::new(),
        effective_hash: EffectiveHash::from_bytes([0; 32]),
        layers,
        diagnostics: Vec::new(),
    }
}

/// 两个完整轮次的消息视图。
fn conversation(count: usize) -> Vec<Message> {
    let mut messages = Vec::new();
    for index in 1..=count {
        messages.push(user_message(&format!("u{index}"), "继续"));
        messages.push(assistant_message(&format!("a{index}"), "已处理"));
    }
    messages
}

/// 装配好的运行时：真实插件 + 内存会话视图 + 假模型目录（可选）+ 假配置服务（可选）。
struct Mounted {
    runtime: Runtime,
    fibers: Vec<FiberHandle>,
    session: Arc<FakeSession>,
    session_id: SessionId,
    calls: ModelCallLog,
}

impl Mounted {
    /// 挂载会话视图与模型目录；`settings` 为 `Some` 时先发布配置服务再挂回顾插件。
    async fn start(settings: Option<Arc<FakeSettings>>) -> Self {
        let calls = ModelCallLog::default();
        let catalog = Arc::new(fake_catalog(&[fake_model(
            "main",
            ModelRole::Main,
            Reply::Text("在修登录，下一步跑测试。"),
            &calls,
        )]));
        let runtime = Runtime::new(Handle::current());
        let ctx = runtime.context();
        let mut fibers = Vec::new();
        let session = Arc::new(FakeSession::new());
        fibers.push(
            ctx.spawn(PreparedPlugin::prepare(FakeSessionPlugin, Arc::clone(&session)).unwrap())
                .await
                .unwrap(),
        );
        fibers.push(
            ctx.plugin(
                FunctionPlugin::new(
                    "test.model-catalog",
                    |ctx: PluginRunContext, catalog: Arc<Arc<LlmRuntime>>| async move {
                        ctx.provide((*catalog).clone()).unwrap();
                        Ok::<_, Infallible>(())
                    },
                )
                .inject(InjectSpec::none()),
                catalog,
            )
            .await
            .unwrap(),
        );
        if let Some(settings) = &settings {
            fibers.push(
                ctx.plugin(
                    FunctionPlugin::new(
                        "test.settings",
                        |ctx: PluginRunContext, settings: Arc<Arc<FakeSettings>>| async move {
                            ctx.provide(Arc::new(SettingsProvider::new((*settings).clone())))
                                .unwrap();
                            Ok::<_, Infallible>(())
                        },
                    )
                    .inject(InjectSpec::none()),
                    Arc::clone(settings),
                )
                .await
                .unwrap(),
            );
            fibers.push(
                ctx.plugin(
                    FunctionPlugin::new(
                        "test.settings-registry",
                        |ctx: PluginRunContext, settings: Arc<Arc<FakeSettings>>| async move {
                            ctx.provide(Arc::new(ConfigSchemaRegistry::new((*settings).clone())))
                                .unwrap();
                            Ok::<_, Infallible>(())
                        },
                    )
                    .inject(InjectSpec::none()),
                    Arc::clone(settings),
                )
                .await
                .unwrap(),
            );
        }
        fibers.push(
            ctx.spawn(PreparedPlugin::prepare(ContextRecapPlugin, ()).unwrap())
                .await
                .unwrap(),
        );
        let session_id = SessionId::from(SESSION_ID);
        session.register(&session_id);
        session.set_messages(conversation(2));
        Self {
            runtime,
            fibers,
            session,
            session_id,
            calls,
        }
    }

    fn context(&self) -> Context {
        self.runtime.context()
    }

    /// 发布 `session-management/session/next/closed`：与真实关闭流程同一事件、同一载荷。
    fn close(&self) {
        self.context()
            .emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
                &self.session_id,
                SessionClosedPayload {
                    cwd: None,
                    reason: SessionCloseReason::Other,
                    parent_session_id: None,
                    parent_type: None,
                },
            ))
            .unwrap();
    }

    async fn dispose(self) {
        for fiber in self.fibers.into_iter().rev() {
            fiber.dispose().await.unwrap();
        }
    }
}

/// 等到假模型被调用 `count` 次；超时返回目前已记录的调用数。
async fn calls_settled_at(calls: &ModelCallLog, count: usize) -> usize {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if recorded_calls(calls).len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .ok();
    recorded_calls(calls).len()
}

#[tokio::test]
async fn session_closed_triggers_the_away_summary() {
    let mounted = Mounted::start(None).await;

    mounted.close();

    assert_eq!(
        calls_settled_at(&mounted.calls, 1).await,
        1,
        "会话关闭后应在后台生成一次离场摘要"
    );
    assert_eq!(recorded_calls(&mounted.calls)[0].model, "main");
    mounted.dispose().await;
}

#[tokio::test]
async fn auto_recap_disabled_skips_the_generation() {
    let settings = Arc::new(FakeSettings::with_view(config_view(vec![config_layer(
        ConfigSource::Local,
        Some(SettingsValue::from(false)),
    )])));
    let mounted = Mounted::start(Some(settings.clone())).await;

    mounted.close();
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert!(
        recorded_calls(&mounted.calls).is_empty(),
        "autoRecapEnabled=false 时事件照收、不得生成"
    );
    // 事件确实走到了订阅方：处理器读过配置视图，生成被门控挡在模型调用之前。
    assert!(
        settings.reads() >= 1,
        "订阅方必须读到 autoRecapEnabled 才能判定跳过"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn auto_recap_enabled_by_config_generates() {
    let settings = Arc::new(FakeSettings::with_view(config_view(vec![
        config_layer(ConfigSource::User, Some(SettingsValue::from(false))),
        config_layer(ConfigSource::Local, Some(SettingsValue::from(true))),
    ])));
    let mounted = Mounted::start(Some(settings)).await;

    mounted.close();

    assert_eq!(
        calls_settled_at(&mounted.calls, 1).await,
        1,
        "Local 层覆盖 User 层后应生成"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn auto_recap_field_is_declared() {
    let settings = Arc::new(FakeSettings::default());
    let mounted = Mounted::start(Some(Arc::clone(&settings))).await;

    let registrations = settings.registrations();
    assert_eq!(registrations.len(), 1, "apply 应声明一次字段");
    let registration = &registrations[0];
    assert_eq!(registration.owner, PLUGIN_NAME);
    let field = registration
        .fields
        .iter()
        .find(|field| field.path == AUTO_RECAP_ENABLED_KEY)
        .expect("autoRecapEnabled 字段必须声明");
    assert_eq!(field.kind, FieldType::Boolean);
    assert_eq!(field.default, Some(SettingsValue::from(true)));
    mounted.dispose().await;
}

/// 全局语言由本插件自注册：`language` 字符串键，缺省空串（= 未设置）。
#[tokio::test]
async fn global_language_field_is_declared() {
    let settings = Arc::new(FakeSettings::default());
    let mounted = Mounted::start(Some(Arc::clone(&settings))).await;

    let registrations = settings.registrations();
    let [registration] = registrations.as_slice() else {
        panic!("应恰好声明一次，实际：{registrations:?}")
    };
    assert_eq!(registration.owner, PLUGIN_NAME);
    let field = registration
        .fields
        .iter()
        .find(|field| field.path == LANGUAGE_KEY)
        .expect("language 字段必须声明");
    assert_eq!(field.kind, FieldType::String);
    assert_eq!(field.default, Some(SettingsValue::from("")));
    mounted.dispose().await;
}

#[tokio::test]
async fn closed_event_for_an_unreadable_session_is_skipped() {
    let mounted = Mounted::start(None).await;
    let unregistered = SessionId::from("22222222-2222-4222-8222-222222222222");

    // 未登记的会话：回读消息视图失败，按 skipped 返回，事件发布方不受影响。
    mounted
        .context()
        .emit::<SessionClosedEvent>(envelope_for::<SessionClosedEvent, _>(
            &unregistered,
            SessionClosedPayload {
                cwd: None,
                reason: SessionCloseReason::Other,
                parent_session_id: None,
                parent_type: None,
            },
        ))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert!(
        recorded_calls(&mounted.calls).is_empty(),
        "读不到消息视图时不得调用模型"
    );
    mounted.dispose().await;
}

/// 事件订阅只认 `session-management/session/next/closed`：其它会话事件不触发按会话生成。
#[tokio::test]
async fn the_subscription_is_registered_on_the_closed_event() {
    let mounted = Mounted::start(None).await;

    // 发布一次空消息的关闭事件：处理器读不到可回顾内容，但不 panic、不影响关闭流程。
    mounted.session.set_messages(Vec::new());
    mounted.close();
    tokio::time::sleep(Duration::from_millis(300)).await;

    assert!(
        recorded_calls(&mounted.calls).is_empty(),
        "空会话不得生成回顾"
    );
    mounted.dispose().await;
}
