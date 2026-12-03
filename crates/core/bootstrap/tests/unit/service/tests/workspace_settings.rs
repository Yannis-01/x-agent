use crate::LocalService;
use configuration_and_feature_flags_contracts::services::{
    ConfigSchemaRegistry, SettingsProvider, SettingsWriter,
};
use configuration_and_feature_flags_contracts::settings::{
    ConfigRead, ConfigSource, FieldSpec, Registration, WorkspaceBinding, WritableSource,
    WriteFields,
};
use cordis_rs::{FiberState, InjectSpec, Plugin, PluginRunContext};
use core_contracts::PluginId;
use std::{convert::Infallible, io, path::PathBuf};

struct SettingsConsumer;

impl Plugin for SettingsConsumer {
    type Config = PathBuf;
    type Input = PathBuf;
    type PrepareError = Infallible;
    type ApplyError = io::Error;

    fn name(&self) -> &str {
        "test.settings-consumer"
    }

    fn prepare(&self, root: PathBuf) -> Result<Self::Input, Infallible> {
        Ok(root)
    }

    fn inject(&self, _: &Self::Input) -> InjectSpec {
        InjectSpec::none()
            .require::<ConfigSchemaRegistry>()
            .require::<SettingsProvider>()
            .require::<SettingsWriter>()
    }

    async fn apply(&self, ctx: PluginRunContext, root: &Self::Input) -> io::Result<()> {
        let registry = ctx
            .service_snapshot::<ConfigSchemaRegistry>()
            .map_err(io::Error::other)?;
        let reader = ctx
            .service_snapshot::<SettingsProvider>()
            .map_err(io::Error::other)?;
        let writer = ctx
            .service_snapshot::<SettingsWriter>()
            .map_err(io::Error::other)?;
        registry
            .register_fields(Registration::new(self.name(), [FieldSpec::string("label")]))
            .map_err(io::Error::other)?;
        let workspace = reader
            .bind_workspace(WorkspaceBinding {
                root: root.clone(),
                directory: root.clone(),
                enabled_sources: Some(vec![ConfigSource::Project]),
                flag_document: None,
            })
            .await
            .map_err(io::Error::other)?;
        let ConfigRead::Layer(layer) = reader
            .read_config(&workspace, Some(ConfigSource::Project))
            .await
            .map_err(io::Error::other)?
        else {
            return Err(io::Error::other("expected project settings"));
        };
        let hash = layer
            .layer
            .hash
            .ok_or_else(|| io::Error::other("missing layer hash"))?;
        let patch = [("label".to_owned(), "project".into())]
            .into_iter()
            .collect();
        writer
            .write_fields(
                &workspace,
                WriteFields::patch(WritableSource::Project, hash, patch),
            )
            .await
            .map_err(io::Error::other)?;
        Ok(())
    }
}

#[tokio::test]
async fn serve_publishes_settings_to_internal_plugins() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let mut service = LocalService::open(
        &temp.path().join("data"),
        "127.0.0.1:0".parse().unwrap(),
        "launcher",
    )
    .await
    .unwrap();
    let state = service
        .runtime
        .mount(
            PluginId::from(SettingsConsumer.name()),
            SettingsConsumer,
            project.clone(),
        )
        .await
        .unwrap();
    assert_eq!(state, FiberState::Active);
    let contents = std::fs::read(project.join(".cac/settings.json")).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&contents).unwrap(),
        serde_json::json!({"label": "project"})
    );
    service.runtime.shutdown().await.unwrap();
}
