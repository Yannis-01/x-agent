//! SDV for memory-agents plugin lifecycle, ownership and prompt section.
use std::{
    convert::Infallible,
    io,
    sync::atomic::{AtomicU64, Ordering},
    sync::{Arc, Mutex},
};

use codeagent_plugin_memory_management::memory_agents::{
    AGENT_MEMORY_SECTION_NAME, Factory, MemoryAgentsConfig, MemoryAgentsPlugin, PLUGIN_ID,
};
use context_management_contracts::context::context_prompt::{
    ContextPromptApi, HookHandle, PostSystemPromptHook, PromptError, PromptOpts, PromptSection,
    PromptSectionHandle,
};
use context_management_contracts::context::service::ContextPromptService;
use context_management_contracts::memory::MemoryAgentsService;
use context_management_contracts::{BoxFuture, SessionId};
use cordis_plugin_sdk::{FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, Service};

struct FakePrompt {
    next: AtomicU64,
    sections: Arc<Mutex<Vec<(u64, String)>>>,
}

impl FakePrompt {
    fn new() -> Self {
        Self {
            next: AtomicU64::new(0),
            sections: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl ContextPromptApi for FakePrompt {
    fn get_system_prompt<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _opts: PromptOpts,
    ) -> BoxFuture<'a, Result<Vec<String>, PromptError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn register_post_system_prompt_hook(
        &self,
        _hook: PostSystemPromptHook,
    ) -> Result<HookHandle, PromptError> {
        Ok(HookHandle { id: 1 })
    }
    fn unregister_post_system_prompt_hook(&self, _handle: HookHandle) -> Result<(), PromptError> {
        Ok(())
    }
    fn register_section(&self, section: PromptSection) -> Result<PromptSectionHandle, PromptError> {
        let id = self.next.fetch_add(1, Ordering::SeqCst) + 1;
        self.sections.lock().unwrap().push((id, section.name));
        Ok(PromptSectionHandle { id })
    }
    fn unregister_section(&self, handle: PromptSectionHandle) -> Result<(), PromptError> {
        self.sections
            .lock()
            .unwrap()
            .retain(|(id, _)| *id != handle.id);
        Ok(())
    }
    fn register_system_prompt_template(&self, _template: String) -> Result<(), PromptError> {
        Ok(())
    }
    fn invalidate_sections(&self, _session_id: &SessionId) -> Result<(), PromptError> {
        Ok(())
    }
}

struct FakePromptPlugin;
impl Plugin for FakePromptPlugin {
    type Config = FakePrompt;
    type Input = FakePrompt;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.fake.agent-prompt"
    }
    fn prepare(&self, config: Self::Config) -> Result<Self::Input, Self::PrepareError> {
        Ok(config)
    }
    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, context: PluginRunContext, input: &Self::Input) -> Result<(), io::Error> {
        let prompt = FakePrompt {
            next: AtomicU64::new(input.next.load(Ordering::SeqCst)),
            sections: Arc::clone(&input.sections),
        };
        context
            .provide(Arc::new(ContextPromptService {
                api: Box::new(prompt),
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
        "test.foreign.memory-agents"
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
    assert_eq!(MemoryAgentsService::NAME, "codeagent.memory.agents");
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
async fn lifecycle_registers_section_and_retires_service() {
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
    let prompt = FakePrompt::new();
    let sections = Arc::clone(&prompt.sections);
    context.plugin(FakePromptPlugin, prompt).await.unwrap();
    let fiber = context
        .plugin(
            MemoryAgentsPlugin,
            MemoryAgentsConfig {
                home_dir: Some(temp.path().to_path_buf()),
                memory_base: Some(temp.path().join(".cac")),
                remote_memory_base: false,
                auto_memory_enabled: true,
                include_external: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    assert!(context.get::<MemoryAgentsService>().is_ok());
    assert!(
        sections
            .lock()
            .unwrap()
            .iter()
            .any(|(_, name)| name == AGENT_MEMORY_SECTION_NAME)
    );
    fiber.dispose().await.unwrap();
    assert!(context.get::<MemoryAgentsService>().is_err());
    assert!(sections.lock().unwrap().is_empty());
    fs.dispose().await.unwrap();
}
