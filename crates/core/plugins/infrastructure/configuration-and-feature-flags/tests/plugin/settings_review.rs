use codeagent_plugin_configuration_and_feature_flags::settings::{SettingsPaths, WorkspaceBinding};
use configuration_and_feature_flags_contracts::services::settings_events::ReviewSettingsChange;
use configuration_and_feature_flags_contracts::settings::*;
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, Plugin, PluginRunContext, PreparedPlugin, ResourceError,
    Runtime,
};
use std::convert::Infallible;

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
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, engine) = super::settings_support::mount(&root, paths).await;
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

#[tokio::test]
async fn model_inputs_use_accepted_layers_and_only_custom_providers_are_writable() {
    use codeagent_plugin_configuration_and_feature_flags::{
        ModelProviderSettings, settings::ProjectModelSettings,
    };
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let paths = SettingsPaths {
        home_dir: temp.path().into(),
        user_dir: temp.path().join("user"),
        additional_dir: None,
    };
    let project = temp.path().join("workspace");
    fs::create_dir_all(project.join(".cac")).unwrap();
    fs::create_dir(&paths.user_dir).unwrap();
    let local = project.join(".cac/settings.local.json");
    let user = paths.user_dir.join("settings.json");
    fs::write(&local, r#"{"model":"local"}"#).unwrap();
    let original = r#"{"model":"user","private":true,"enterprise":{"providers":{},"other":1}}"#;
    fs::write(&user, original).unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    let (fiber, engine) = super::settings_support::mount(&root, paths).await;
    let models = super::published_service::<ModelProviderSettings>(&root);
    let target = ProjectModelSettings::resolve(&project).unwrap();
    let workspace = engine
        .bind_workspace(WorkspaceBinding {
            root: project.clone(),
            directory: project,
            enabled_sources: Some(vec![ConfigSource::Local]),
            flag_document: None,
        })
        .unwrap();
    engine.read_config(&workspace, None).await.unwrap();
    root.plugin(ReviewPlugin, ()).await.unwrap();

    let accepted = models.user_snapshot().unwrap().unwrap();
    assert_eq!(
        accepted,
        serde_json::from_str::<Document>(r#"{"model":"user","enterprise":{"providers":{}}}"#)
            .unwrap()
    );
    let mut draft = accepted.clone();
    draft.insert("model".into(), "unrelated".into());
    let mut write = models.lock_user().await.unwrap();
    assert!(matches!(
        write.commit(draft),
        Err(SettingsError::InvalidTarget(_))
    ));
    assert_eq!(fs::read_to_string(&user).unwrap(), original);
    drop(write);

    fs::write(&local, r#"{"model":"vetoed"}"#).unwrap();
    fs::write(&user, r#"{"model":"vetoed"}"#).unwrap();
    engine.refresh_external().await.unwrap();
    assert_eq!(models.user_snapshot().unwrap(), Some(accepted));
    assert_eq!(
        models.project_snapshot(&target).unwrap().unwrap()["model"],
        "local"
    );
    assert!(matches!(
        models.lock_user().await,
        Err(SettingsError::SourceBusy(_))
    ));
    engine.close_workspace(&workspace);
    fiber.dispose().await.unwrap();
    assert!(matches!(
        models.lock_user().await,
        Err(SettingsError::Unavailable(_))
    ));
    assert!(models.user_snapshot().is_err());
    assert!(models.project_snapshot(&target).is_err());
}
