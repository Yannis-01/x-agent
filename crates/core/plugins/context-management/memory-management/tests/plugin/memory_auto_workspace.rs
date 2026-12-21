//! Plugin lifecycle, descriptor, factory ownership and prompt section tests.

use std::{
    convert::Infallible,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use codeagent_plugin_memory_management::memory_auto_workspace::{
    AutoWorkspaceConfig, Factory, MEMORY_SECTION_NAME, MemoryAutoWorkspace,
    MemoryAutoWorkspacePlugin, PLUGIN_ID,
};
use codeagent_plugin_memory_management::memory_stats::{MemoryStatsConfig, MemoryStatsPlugin};
use context_management_contracts::context::context_prompt::{
    ContextPromptApi, HookHandle, PostSystemPromptHook, PromptError, PromptOpts, PromptSection,
    PromptSectionHandle,
};
use context_management_contracts::context::service::ContextPromptService;
use context_management_contracts::memory::MemoryAutoWorkspaceService;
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
        _: &'a SessionId,
        _: PromptOpts,
    ) -> BoxFuture<'a, Result<Vec<String>, PromptError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn register_post_system_prompt_hook(
        &self,
        _: PostSystemPromptHook,
    ) -> Result<HookHandle, PromptError> {
        Ok(HookHandle { id: 1 })
    }
    fn unregister_post_system_prompt_hook(&self, _: HookHandle) -> Result<(), PromptError> {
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
    fn register_system_prompt_template(&self, _: String) -> Result<(), PromptError> {
        Ok(())
    }
    fn invalidate_sections(&self, _: &SessionId) -> Result<(), PromptError> {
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
        "test.fake.auto-workspace-prompt"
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
        "test.foreign.memory-auto-workspace"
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
fn descriptor_and_section_constants() {
    assert_eq!(PLUGIN_ID, "memory_management");
    assert_eq!(MEMORY_SECTION_NAME, "memory");
    assert_eq!(
        MemoryAutoWorkspaceService::NAME,
        "codeagent.memory.auto_workspace"
    );
    let workspace = MemoryAutoWorkspace::new(AutoWorkspaceConfig::default());
    assert!(workspace.config().auto_memory_enabled);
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
async fn lifecycle_registers_prompt_section_and_retires_service() {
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
    let stats = context
        .plugin(MemoryStatsPlugin, MemoryStatsConfig::default())
        .await
        .unwrap();
    let prompt = FakePrompt::new();
    let sections = Arc::clone(&prompt.sections);
    context.plugin(FakePromptPlugin, prompt).await.unwrap();
    let fiber = context
        .plugin(MemoryAutoWorkspacePlugin, AutoWorkspaceConfig::default())
        .await
        .unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    assert!(context.get::<MemoryAutoWorkspaceService>().is_ok());
    assert!(
        sections
            .lock()
            .unwrap()
            .iter()
            .any(|(_, name)| name == MEMORY_SECTION_NAME)
    );
    fiber.dispose().await.unwrap();
    assert!(context.get::<MemoryAutoWorkspaceService>().is_err());
    assert!(sections.lock().unwrap().is_empty());
    stats.dispose().await.unwrap();
    fs.dispose().await.unwrap();
}
