//! SDV for memory-experience plugin lifecycle, ownership and attachment serializer.
use std::{
    collections::HashMap,
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};

use codeagent_plugin_memory_management::memory_experience::{
    ATTACHMENT_RELEVANT_EXPERIENCES, Factory, MemoryExperienceConfig, MemoryExperiencePlugin,
    PLUGIN_ID,
};
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPayload, AttachmentContext, AttachmentSectionHandle,
    AttachmentSerializeService, ContextAttachmentsApi, StaticAttachmentProvider,
};
use context_management_contracts::context::service::ContextAttachmentsService;
use context_management_contracts::session::{
    AttachmentMessage, AttachmentMessageExt, SessionError,
};
use context_management_contracts::{BoxFuture, SessionId};
use cordis_plugin_sdk::{FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, Service};
use model_access_contracts::inference::AdapterMessage;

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
    ) -> Result<AdapterMessage, SessionError> {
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
        Ok(AttachmentSectionHandle { id: 1 })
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
        "test.fake.experience-attachments"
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

struct Foreign;
impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.foreign.memory-experience"
    }
    fn prepare(&self, (): ()) -> Result<(), Infallible> {
        Ok(())
    }
    fn inject(&self, (): &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, _: PluginRunContext, _: &()) -> Result<(), io::Error> {
        Ok(())
    }
}

#[test]
fn descriptor_and_slot_identity() {
    assert_eq!(PLUGIN_ID, "memory_management");
    assert_eq!(
        context_management_contracts::memory::MemoryExperienceService::NAME,
        "codeagent.memory.experience"
    );
    assert_eq!(
        context_management_contracts::memory::MemoryMigrationService::NAME,
        "codeagent.memory.migration"
    );
}

#[tokio::test]
async fn factory_rejects_foreign_component() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let error = Factory
        .activate(&runtime.context(), Foreign, ())
        .await
        .err()
        .expect("wrong owner");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn lifecycle_registers_serializer_and_retires_service() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fs = context
        .plugin(
            codeagent_plugin_fs::FileSystemPlugin,
            codeagent_plugin_fs::FileSystemConfig::new(temp.path()),
        )
        .await
        .unwrap();
    let attachments = FakeAttachments::new();
    let names = Arc::clone(&attachments.names);
    context
        .plugin(FakeAttachmentsPlugin, attachments.clone())
        .await
        .unwrap();
    let fiber = context
        .plugin(
            MemoryExperiencePlugin,
            MemoryExperienceConfig {
                force_v2: Some(true),
                ..MemoryExperienceConfig::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    assert!(
        context
            .get::<context_management_contracts::memory::MemoryExperienceService>()
            .is_ok()
    );
    assert!(
        names
            .lock()
            .unwrap()
            .iter()
            .any(|value| value == ATTACHMENT_RELEVANT_EXPERIENCES)
    );

    let attachment =
        AttachmentMessage::text(ATTACHMENT_RELEVANT_EXPERIENCES, "[Relevant experience]");
    let adapter = attachments
        .serialize_attachment(&SessionId::from("s1"), &attachment)
        .unwrap();
    assert_eq!(
        adapter.content,
        model_access_contracts::inference::MessageContent::Text("[Relevant experience]".into())
    );

    fiber.dispose().await.unwrap();
    assert!(
        context
            .get::<context_management_contracts::memory::MemoryExperienceService>()
            .is_err()
    );
    fs.dispose().await.unwrap();
}
