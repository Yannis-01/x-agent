//! Settings thresholds, field registration and first-turn attachment injection for
//! memory-auto-workspace.

use std::{
    collections::HashMap,
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use agent_runtime_contracts::execution_and_scheduling::Prompt;
use codeagent_plugin_memory_management::memory_auto_workspace::{
    ATTACHMENT_SESSION_MEMORY_PROMPT, AutoWorkspaceConfig, DEFAULT_SESSION_MEMORY_TEMPLATE,
    MemoryAutoWorkspacePlugin, apply_settings_document, load_session_memory_prompt,
    session_memory_prompt_attachment,
};
use codeagent_plugin_memory_management::memory_stats::{MemoryStatsConfig, MemoryStatsPlugin};
use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, ConfigSchemaRegistry, SettingsBackend, SettingsFuture, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, Document, FieldSpec, Registration, SettingsError, SettingsValue,
    WorkspaceBinding, WorkspaceHandle, WriteFields, WriteResult,
};
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentCollectPhase, AttachmentContext, AttachmentSectionHandle,
    AttachmentSerializeService, ContextAttachmentsApi, StaticAttachmentProvider,
};
use context_management_contracts::context::service::ContextAttachmentsService;
use context_management_contracts::context::service::context_attachments::AttachmentCollectEvent;
use context_management_contracts::memory::MemoryAutoWorkspaceService;
use context_management_contracts::session::service::SessionClosedEvent;
use context_management_contracts::session::session::{SessionCloseReason, SessionClosedPayload};
use context_management_contracts::session::{
    AttachmentMessage, AttachmentMessageExt, SessionError,
};
use context_management_contracts::{BoxFuture, EventEnvelope, QuerySource, SessionId};
use cordis_plugin_sdk::{
    Context, FiberHandle, FiberState, InjectSpec, Plugin, PluginRunContext, Runtime,
};
use core_contracts::{CancellationToken, ModelRef};
use model_access_contracts::inference::MessageContent;

fn settings_value(value: serde_json::Value) -> SettingsValue {
    serde_json::from_value(value).expect("valid settings value")
}

fn document(entries: &[(&str, serde_json::Value)]) -> Document {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), settings_value(value.clone())))
        .collect()
}

#[test]
fn default_config_uses_absolute_caps_when_threshold_unavailable() {
    let config = AutoWorkspaceConfig::default();
    assert_eq!(config.gate.normal_delta_tokens, 20_000_i64);
    assert_eq!(config.gate.high_delta_tokens, 40_000_i64);
    assert_eq!(config.gate.normal_delta_tokens_cap, 20_000_i64);
    assert_eq!(config.gate.high_delta_tokens_cap, 40_000_i64);
}

#[test]
fn apply_settings_document_recomputes_thresholds_without_auto_compact_threshold() {
    let mut config = AutoWorkspaceConfig::default();
    let gate_only = document(&[(
        "autoMemoryGate",
        serde_json::json!({
            "normalDeltaRatio": 0.08_f64,
            "highDeltaRatio": 0.12_f64
        }),
    )]);
    apply_settings_document(&gate_only, &mut config);
    assert_eq!(config.gate.normal_delta_tokens, 20_000_i64);
    assert_eq!(config.gate.high_delta_tokens, 40_000_i64);

    let mut config = AutoWorkspaceConfig::default();
    let threshold_only = document(&[("autoCompactThreshold", serde_json::json!(100_000_i64))]);
    apply_settings_document(&threshold_only, &mut config);
    assert_eq!(config.gate.normal_delta_tokens, 10_000_i64);
    assert_eq!(config.gate.high_delta_tokens, 20_000_i64);

    let mut config = AutoWorkspaceConfig::default();
    let capped = document(&[
        ("autoCompactThreshold", serde_json::json!(1_000_000_i64)),
        (
            "autoMemoryGate",
            serde_json::json!({
                "normalDeltaTokensCap": 50_000_i64,
                "highDeltaTokensCap": 60_000_i64
            }),
        ),
    ]);
    apply_settings_document(&capped, &mut config);
    assert_eq!(config.gate.normal_delta_tokens, 50_000_i64);
    assert_eq!(config.gate.high_delta_tokens, 60_000_i64);
}

#[test]
fn session_memory_attachment_prefers_custom_template_and_mutes() {
    let home = tempfile::tempdir().unwrap();
    let base = home.path().to_string_lossy().into_owned();
    let fallback = session_memory_prompt_attachment(Some(&base));
    assert_eq!(fallback.subtype, ATTACHMENT_SESSION_MEMORY_PROMPT);
    assert!(fallback.head.is_mute);
    assert_eq!(
        fallback.content,
        serde_json::Value::String(DEFAULT_SESSION_MEMORY_TEMPLATE.to_owned())
    );
    let config_dir = home.path().join(".cac/session-memory/config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(config_dir.join("template.md"), "CUSTOM FIRST TURN TEMPLATE").unwrap();
    let custom = session_memory_prompt_attachment(Some(&base));
    assert_eq!(
        custom.content,
        serde_json::Value::String("CUSTOM FIRST TURN TEMPLATE".to_owned())
    );
}

#[derive(Clone)]
struct FakeAttachments {
    registered: Arc<Mutex<HashMap<String, Box<dyn AttachmentSerializeService>>>>,
    names: Arc<Mutex<Vec<String>>>,
}

impl FakeAttachments {
    fn new() -> Self {
        Self {
            registered: Arc::new(Mutex::new(HashMap::new())),
            names: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ContextAttachmentsApi for FakeAttachments {
    fn collect_attachments<'a>(
        &'a self,
        _payload: AttachmentCollectPayload,
    ) -> BoxFuture<'a, Result<Vec<AttachmentMessage>, SessionError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn static_attachments(
        &self,
        _context: &AttachmentContext,
    ) -> Result<Vec<AttachmentMessage>, SessionError> {
        Ok(Vec::new())
    }
    fn serialize_attachment(
        &self,
        _session_id: &SessionId,
        attachment: &AttachmentMessage,
    ) -> Result<model_access_contracts::inference::AdapterMessage, SessionError> {
        let guard = self.registered.lock().unwrap();
        let service = guard
            .get(&attachment.subtype)
            .ok_or_else(|| SessionError::InvalidInput("unregistered".into()))?;
        service.serialize_attachment(attachment)
    }
    fn register_attachment_serialize_service(
        &self,
        subtype: &str,
        service: Box<dyn AttachmentSerializeService>,
    ) -> Result<(), SessionError> {
        self.registered
            .lock()
            .unwrap()
            .insert(subtype.to_owned(), service);
        self.names.lock().unwrap().push(subtype.to_owned());
        Ok(())
    }
    fn register_static_section(
        &self,
        _name: &str,
        _get_attachment: Arc<StaticAttachmentProvider>,
    ) -> Result<AttachmentSectionHandle, SessionError> {
        Ok(AttachmentSectionHandle { id: 1_u64 })
    }
    fn unregister_static_section(
        &self,
        _handle: AttachmentSectionHandle,
    ) -> Result<(), SessionError> {
        Ok(())
    }
}

struct FakeAttachmentsPlugin;

impl Plugin for FakeAttachmentsPlugin {
    type Config = FakeAttachments;
    type Input = FakeAttachments;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.fake.auto-workspace-attachments"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> Result<(), io::Error> {
        context
            .provide(Arc::new(ContextAttachmentsService {
                api: Box::new(input.clone()),
            }))
            .map(|_| ())
            .map_err(io::Error::other)
    }
}

#[derive(Default)]
struct FakeSettings {
    registrations: Mutex<Vec<Registration>>,
}

impl FakeSettings {
    fn declared_fields(&self) -> Vec<(String, String)> {
        self.registrations
            .lock()
            .unwrap()
            .iter()
            .flat_map(|registration| {
                registration
                    .fields
                    .iter()
                    .map(move |field| (registration.owner.clone(), field.path.clone()))
            })
            .collect()
    }
}

impl SettingsBackend for FakeSettings {
    fn register_fields(&self, registration: Registration) -> Result<(), SettingsError> {
        let mut registrations = self.registrations.lock().unwrap();
        for existing in registrations.iter() {
            for existing_field in &existing.fields {
                for field in &registration.fields {
                    if existing_field.path == field.path && existing.owner != registration.owner {
                        return Err(SettingsError::FieldOwnershipConflict {
                            path: field.path.clone(),
                            requested_owner: registration.owner.clone(),
                            registered_owner: existing.owner.clone(),
                        });
                    }
                }
            }
        }
        registrations.push(registration);
        Ok(())
    }

    fn bind_workspace(&self, _: WorkspaceBinding) -> SettingsFuture<'_, BoundWorkspace> {
        Box::pin(async { Err(SettingsError::Unavailable("read-only test backend".into())) })
    }

    fn read_config<'a>(
        &'a self,
        _: &'a WorkspaceHandle,
        _: Option<ConfigSource>,
    ) -> SettingsFuture<'a, ConfigRead> {
        Box::pin(async { Err(SettingsError::Unavailable("read-only test backend".into())) })
    }

    fn write_fields<'a>(
        &'a self,
        _: &'a WorkspaceHandle,
        _: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("read-only test backend".into())) })
    }

    fn write_fields_as<'a>(
        &'a self,
        _: &'a str,
        _: &'a WorkspaceHandle,
        _: WriteFields,
    ) -> SettingsFuture<'a, WriteResult> {
        Box::pin(async { Err(SettingsError::Unavailable("read-only test backend".into())) })
    }
}

struct FakeSettingsPlugin;

impl Plugin for FakeSettingsPlugin {
    type Config = Arc<FakeSettings>;
    type Input = Arc<FakeSettings>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.fake.auto-workspace-settings"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> Result<(), io::Error> {
        let backend: Arc<dyn SettingsBackend> = input.clone();
        context
            .provide(Arc::new(ConfigSchemaRegistry::new(backend.clone())))
            .map(|_| ())
            .map_err(io::Error::other)?;
        context
            .provide(Arc::new(SettingsProvider::new(backend)))
            .map(|_| ())
            .map_err(io::Error::other)
    }
}

struct Harness {
    _runtime: Runtime,
    _temp: tempfile::TempDir,
    root: Context,
    attachments: FakeAttachments,
    settings: Arc<FakeSettings>,
    _fiber: FiberHandle,
}

async fn mount() -> Harness {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let temp = tempfile::tempdir().unwrap();
    root.plugin(
        codeagent_plugin_fs::FileSystemPlugin,
        codeagent_plugin_fs::FileSystemConfig::new(temp.path()),
    )
    .await
    .unwrap();
    root.plugin(MemoryStatsPlugin, MemoryStatsConfig::default())
        .await
        .unwrap();
    let attachments = FakeAttachments::new();
    root.plugin(FakeAttachmentsPlugin, attachments.clone())
        .await
        .unwrap();
    let settings = Arc::new(FakeSettings::default());
    root.plugin(FakeSettingsPlugin, Arc::clone(&settings))
        .await
        .unwrap();
    root.get::<ConfigSchemaRegistry>()
        .unwrap()
        .call(|registry, _| {
            registry.register_fields(Registration::new(
                "memory_workspace",
                [
                    FieldSpec::boolean("autoMemoryEnabled"),
                    FieldSpec::string("autoMemoryDirectory"),
                ],
            ))
        })
        .unwrap()
        .unwrap();
    let fiber = root
        .plugin(MemoryAutoWorkspacePlugin, AutoWorkspaceConfig::default())
        .await
        .unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    assert!(root.get::<MemoryAutoWorkspaceService>().is_ok());
    Harness {
        _runtime: runtime,
        _temp: temp,
        root,
        attachments,
        settings,
        _fiber: fiber,
    }
}

fn prompt_phase() -> AttachmentCollectPhase {
    AttachmentCollectPhase::UserPromptSubmit {
        prompt: Prompt::text("hello"),
    }
}

async fn collect_attachments(
    root: &Context,
    session: &str,
    source: &str,
    phase: AttachmentCollectPhase,
) -> Vec<AttachmentMessage> {
    let payload = AttachmentCollectPayload {
        session_id: SessionId::from(session),
        query_source: QuerySource(source.to_owned()),
        model: ModelRef {
            provider_id: Some("test".to_owned()),
            model_id: "model-x".to_owned(),
        },
        messages: Vec::new(),
        cancellation: CancellationToken::new(),
        phase,
        attachments: Vec::new(),
    };
    root.waterfall::<AttachmentCollectEvent, _, _>(payload, |payload| async move {
        Ok::<Vec<AttachmentMessage>, cordis_plugin_sdk::CallbackError>(payload.attachments)
    })
    .await
    .expect("attachment waterfall dispatches")
}

fn session_prompt_attachments(attachments: &[AttachmentMessage]) -> Vec<&AttachmentMessage> {
    attachments
        .iter()
        .filter(|attachment| attachment.subtype == ATTACHMENT_SESSION_MEMORY_PROMPT)
        .collect()
}

#[tokio::test]
async fn plugin_registers_owned_fields_without_duplicate_workspace_fields() {
    let harness = mount().await;
    let declared = harness.settings.declared_fields();
    let owned: Vec<String> = declared
        .iter()
        .filter(|(owner, _)| owner == "memory_auto_workspace")
        .map(|(_, path)| path.clone())
        .collect();
    for expected in [
        "memoryExtractEnabled",
        "memoryExtractInterval",
        "autoMemoryGate",
    ] {
        assert!(
            owned.iter().any(|path| path == expected),
            "missing registered field {expected}"
        );
    }
    assert!(!owned.iter().any(|path| path == "autoCompactThreshold"));
    assert!(!owned.iter().any(|path| path == "autoMemoryEnabled"));
    assert!(!owned.iter().any(|path| path == "autoMemoryDirectory"));
    assert!(
        declared
            .iter()
            .any(|(owner, path)| owner == "memory_workspace" && path == "autoMemoryEnabled")
    );
}

#[tokio::test]
async fn first_main_prompt_injects_session_memory_without_reenabling_extraction() {
    let harness = mount().await;
    let root = &harness.root;

    let names = harness.attachments.names.lock().unwrap().clone();
    assert!(
        names
            .iter()
            .any(|name| name == ATTACHMENT_SESSION_MEMORY_PROMPT)
    );
    let sample = AttachmentMessage::text(ATTACHMENT_SESSION_MEMORY_PROMPT, "template body");
    let adapter = harness
        .attachments
        .serialize_attachment(&SessionId::from("s1"), &sample)
        .unwrap();
    assert_eq!(
        adapter.content,
        MessageContent::Text("template body".to_owned())
    );

    let subagent = collect_attachments(root, "s1", "subagent", prompt_phase()).await;
    assert!(session_prompt_attachments(&subagent).is_empty());

    let first = collect_attachments(root, "s1", "main", prompt_phase()).await;
    let injected = session_prompt_attachments(&first);
    assert_eq!(injected.len(), 1_usize);
    assert!(injected[0].head.is_mute);
    let expected = load_session_memory_prompt(None);
    assert!(!expected.is_empty());
    assert_eq!(injected[0].content, serde_json::Value::String(expected));

    let second = collect_attachments(root, "s1", "main", prompt_phase()).await;
    assert!(session_prompt_attachments(&second).is_empty());

    let closed = EventEnvelope::new(
        "00000000-0000-7000-8000-000000000000",
        "test",
        "1970-01-01T00:00:00.000Z",
        SessionClosedPayload {
            cwd: None,
            reason: SessionCloseReason::UserRequest,
            parent_session_id: None,
            parent_type: None,
        },
    )
    .with_session_id("s1");
    root.emit::<SessionClosedEvent>(closed)
        .expect("session closed event dispatches");
    let mut reinjected = false;
    for _ in 0..100_u32 {
        let attachments = collect_attachments(root, "s1", "main", prompt_phase()).await;
        if !session_prompt_attachments(&attachments).is_empty() {
            reinjected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10_u64)).await;
    }
    assert!(
        reinjected,
        "session close must clear first-turn injection dedup state"
    );
}
