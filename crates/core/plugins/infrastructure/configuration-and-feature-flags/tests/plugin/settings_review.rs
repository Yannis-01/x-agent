use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{SettingsEngine, SettingsPaths, WorkspaceBinding},
};
use configuration_and_feature_flags_contracts::services::settings_events::ReviewSettingsChange;
use configuration_and_feature_flags_contracts::settings::*;
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, PreparedPlugin, ResourceError,
    Runtime,
};
use std::{convert::Infallible, sync::Arc};

struct ReviewPlugin;
impl Plugin for ReviewPlugin {
    type Config = ();
    type Input = ();
    type PrepareError = Infallible;
    type ApplyError = ResourceError;
    fn name(&self) -> &str {
        "policy-review"
    }
    fn prepare(&self, input: ()) -> Result<(), Infallible> {
        Ok(input)
    }
    fn inject(&self, _: &()) -> InjectSpec {
        InjectSpec::none()
    }
    async fn apply(&self, ctx: PluginRunContext, _: &()) -> Result<(), ResourceError> {
        ctx.on(
            Listener::<ReviewSettingsChange>::responder(|_, _| async { Ok(Some(2)) })
                .options(ListenerOptions::global()),
        )?;
        Ok(())
    }
}

#[tokio::test]
async fn real_cordis_responder_can_veto_and_its_absence_is_diagnosed_for_configured_hooks() {
    let temp = tempfile::tempdir().unwrap();
    let paths = SettingsPaths {
        home_dir: temp.path().into(),
        user_dir: temp.path().join("user"),
        additional_dir: None,
    };
    std::fs::create_dir(&paths.user_dir).unwrap();
    let file = paths.user_dir.join("settings.json");
    std::fs::write(&file, r#"{"model":"old","hooks":{"ConfigChange":[{}]}}"#).unwrap();
    let engine = Arc::new(SettingsEngine::new(paths));
    engine
        .register_fields(Registration::new("model", [FieldSpec::string("model")]))
        .unwrap();
    engine
        .register_fields(Registration::new(
            "hooks",
            [FieldSpec::object("hooks").open()],
        ))
        .unwrap();
    let workspace = engine
        .bind_workspace(WorkspaceBinding {
            root: temp.path().into(),
            directory: temp.path().into(),
            enabled_sources: Some(vec![ConfigSource::User]),
            flag_document: None,
        })
        .unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let fiber = root
        .spawn(PreparedPlugin::prepare(SettingsPlugin, engine.clone()).unwrap())
        .await
        .unwrap();
    let reviewer = root
        .spawn(PreparedPlugin::prepare(ReviewPlugin, ()).unwrap())
        .await
        .unwrap();
    engine.read_config(&workspace, None).await.unwrap();
    std::fs::write(&file, r#"{"model":"blocked"}"#).unwrap();
    engine.refresh_external().await.unwrap();
    let ConfigRead::Workspace(view) = engine.read_config(&workspace, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(view.effective["model"], "old");
    reviewer.dispose().await.unwrap();
    std::fs::write(&file, r#"{"model":"new"}"#).unwrap();
    engine.refresh_external().await.unwrap();
    let ConfigRead::Workspace(view) = engine.read_config(&workspace, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(view.effective["model"], "new");
    assert!(
        view.diagnostics
            .iter()
            .any(|issue| issue.message.contains("hook"))
    );
    fiber.dispose().await.unwrap();
}
