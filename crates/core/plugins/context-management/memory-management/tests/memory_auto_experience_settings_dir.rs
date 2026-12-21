//! Auto-experience settings directory parsing and duplicate field registration guard.

use std::{
    convert::Infallible,
    io,
    sync::{Arc, Mutex},
};

use codeagent_plugin_memory_management::memory_auto_experience::{
    AutoExperienceConfig, MemoryAutoExperiencePlugin, read_auto_experience_config,
};
use codeagent_plugin_memory_management::memory_experience::MemoryExperiencePlugin;
use codeagent_plugin_memory_management::memory_index::MemoryIndexPlugin;
use codeagent_plugin_memory_management::memory_stats::{MemoryStatsConfig, MemoryStatsPlugin};
use codeagent_plugin_memory_management::memory_workspace::MemoryWorkspacePlugin;
use configuration_and_feature_flags_contracts::services::{
    BoundWorkspace, ConfigSchemaRegistry, SettingsBackend, SettingsFuture, SettingsProvider,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigLayer, ConfigRead, ConfigSource, Document, LayerStatus, Registration, SettingsError,
    SettingsValue, WorkspaceBinding, WorkspaceHandle, WriteFields, WriteResult,
};
use cordis_plugin_sdk::{FiberState, InjectSpec, Plugin, PluginRunContext, Runtime};

#[derive(Clone, Default)]
struct FakeSettings {
    registrations: Arc<Mutex<Vec<Registration>>>,
    conflicts: Arc<Mutex<Vec<(String, String, String)>>>,
    user: Arc<Mutex<Option<Document>>>,
}

impl FakeSettings {
    fn set_user_document(&self, document: Document) {
        *self.user.lock().unwrap() = Some(document);
    }

    fn conflicts(&self) -> Vec<(String, String, String)> {
        self.conflicts.lock().unwrap().clone()
    }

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
                        self.conflicts.lock().unwrap().push((
                            registration.owner.clone(),
                            field.path.clone(),
                            existing.owner.clone(),
                        ));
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

    fn read_user(&self) -> SettingsFuture<'_, ConfigLayer> {
        let values = self.user.lock().unwrap().clone();
        Box::pin(async move {
            Ok(ConfigLayer {
                source: ConfigSource::User,
                status: LayerStatus::Included,
                values,
                hash: None,
            })
        })
    }
}

struct FakeSettingsPlugin;

impl Plugin for FakeSettingsPlugin {
    type Config = Arc<FakeSettings>;
    type Input = Arc<FakeSettings>;
    type PrepareError = Infallible;
    type ApplyError = io::Error;
    fn name(&self) -> &str {
        "test.fake.auto-experience-settings"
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

fn settings_document(entries: &[(&str, SettingsValue)]) -> Document {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn settings_value(value: serde_json::Value) -> SettingsValue {
    serde_json::from_value(value).expect("valid settings value")
}

#[tokio::test]
async fn config_reads_auto_memory_directory_setting() {
    let fake = Arc::new(FakeSettings::default());
    fake.set_user_document(settings_document(&[
        (
            "autoMemoryDirectory",
            settings_value(serde_json::json!("  /tmp/custom-memory  ")),
        ),
        ("autoMemoryEnabled", settings_value(serde_json::json!(true))),
        ("experienceEnabled", settings_value(serde_json::json!(true))),
    ]));
    let provider = SettingsProvider::new(Arc::clone(&fake) as Arc<dyn SettingsBackend>);
    let config =
        read_auto_experience_config(Some(&provider), &AutoExperienceConfig::default()).await;
    assert_eq!(
        config.auto_memory_directory.as_deref(),
        Some("/tmp/custom-memory")
    );
}

#[tokio::test]
async fn mounting_experience_plugins_has_no_field_ownership_conflict() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let temp = tempfile::tempdir().unwrap();
    let fake = Arc::new(FakeSettings::default());
    fake.set_user_document(settings_document(&[
        ("autoMemoryEnabled", settings_value(serde_json::json!(true))),
        ("experienceEnabled", settings_value(serde_json::json!(true))),
    ]));
    let fs = context
        .plugin(
            codeagent_plugin_fs::FileSystemPlugin,
            codeagent_plugin_fs::FileSystemConfig::new(temp.path()),
        )
        .await
        .unwrap();
    context
        .plugin(FakeSettingsPlugin, Arc::clone(&fake))
        .await
        .unwrap();
    let index = context.plugin(MemoryIndexPlugin, ()).await.unwrap();
    let stats = context
        .plugin(MemoryStatsPlugin, MemoryStatsConfig::default())
        .await
        .unwrap();
    let workspace = context.plugin(MemoryWorkspacePlugin, ()).await.unwrap();
    let experience = context
        .plugin(MemoryExperiencePlugin, Default::default())
        .await
        .unwrap();
    let auto_experience = context
        .plugin(MemoryAutoExperiencePlugin, AutoExperienceConfig::default())
        .await
        .unwrap();
    assert_eq!(workspace.state().state, FiberState::Active);
    assert_eq!(experience.state().state, FiberState::Active);
    assert_eq!(auto_experience.state().state, FiberState::Active);
    assert!(
        fake.conflicts().is_empty(),
        "conflicts: {:?}",
        fake.conflicts()
    );
    let fields = fake.declared_fields();
    assert!(
        fields
            .iter()
            .any(|(owner, path)| owner == "memory_workspace" && path == "autoMemoryEnabled")
    );
    assert!(
        fields
            .iter()
            .any(|(owner, path)| owner == "memory_workspace" && path == "autoMemoryDirectory")
    );
    assert!(
        fields
            .iter()
            .any(|(owner, path)| owner == "memory_experience" && path == "experienceEnabled")
    );
    assert!(
        !fields
            .iter()
            .any(|(owner, _)| owner == "memory_auto_experience")
    );
    auto_experience.dispose().await.unwrap();
    experience.dispose().await.unwrap();
    workspace.dispose().await.unwrap();
    stats.dispose().await.unwrap();
    index.dispose().await.unwrap();
    fs.dispose().await.unwrap();
}
