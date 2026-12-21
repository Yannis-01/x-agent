//! SDV for memory-migration plugin lifecycle and first-recall subscription.
use std::{convert::Infallible, fs, io, path::Path};

use codeagent_plugin_memory_management::memory_migration::{
    DESCRIPTOR, Factory, MemoryMigrationConfig, MemoryMigrationPlugin, PLUGIN_ID,
};
use context_management_contracts::memory::{
    MemoryFirstRecallEvent, MemoryFirstRecallPayload, MemoryMigrationService,
};
use cordis_plugin_sdk::{FiberState, InjectSpec, Plugin, PluginRunContext, Runtime, Service};

struct Foreign;
impl Plugin for Foreign {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.foreign.memory-migration"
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

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

#[test]
fn descriptor_and_slot_identity() {
    assert_eq!(PLUGIN_ID, "memory_management");
    assert_eq!(DESCRIPTOR.plugin_id, "memory_management");
    assert_eq!(MemoryMigrationService::NAME, "codeagent.memory.migration");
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
async fn first_recall_event_triggers_one_time_migration() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        &root.join("contextfs/memories/profile/a/.meta.json"),
        r#"{"title":"Profile A","state":"active","aliases":["Alias A"]}"#,
    );
    write(
        &root.join("contextfs/memories/profile/a/content.md"),
        "Body A\n",
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let fs = context
        .plugin(
            codeagent_plugin_fs::FileSystemPlugin,
            codeagent_plugin_fs::FileSystemConfig::new(root),
        )
        .await
        .unwrap();
    let fiber = context
        .plugin(MemoryMigrationPlugin, MemoryMigrationConfig)
        .await
        .unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    assert!(context.get::<MemoryMigrationService>().is_ok());
    context
        .emit::<MemoryFirstRecallEvent>(
            codeagent_plugin_memory_management::event_envelope::envelope_for::<
                MemoryFirstRecallEvent,
                _,
            >(MemoryFirstRecallPayload {
                memory_dir: root.to_string_lossy().into_owned(),
            }),
        )
        .unwrap();
    assert!(root.join("a.md").exists());
    assert!(root.join("contextfs/memories/.migrated-to-legacy").exists());

    fiber.dispose().await.unwrap();
    assert!(context.get::<MemoryMigrationService>().is_err());
    fs.dispose().await.unwrap();
}
