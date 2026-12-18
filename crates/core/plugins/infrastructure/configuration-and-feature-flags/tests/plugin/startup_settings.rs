use codeagent_plugin_configuration_and_feature_flags::{
    ModelProviderSettings, SettingsPlugin, StartupSettings, UserGlobalSettings,
    settings::{ProjectModelSettings, SettingsEngine, SettingsPaths},
};
use configuration_and_feature_flags_contracts::settings::*;
use cordis_plugin_sdk::{Context, FiberHandle, PreparedPlugin, Runtime};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Arc};

fn doc(value: Value) -> Document {
    serde_json::from_value(value).unwrap()
}

fn binding(home: &Path) -> WorkspaceBinding {
    let root = home.join("workspace");
    WorkspaceBinding {
        directory: root.clone(),
        root,
        enabled_sources: None,
        flag_document: None,
    }
}

async fn mount(
    ctx: &Context,
    home: &Path,
    startup: StartupSettings,
) -> (FiberHandle, Arc<SettingsEngine>) {
    let paths = SettingsPaths {
        home_dir: home.into(),
        user_dir: home.join("user"),
        additional_dir: None,
    };
    fs::create_dir(&paths.user_dir).unwrap();
    fs::write(
        paths.user_dir.join("settings.json"),
        r#"{"permissions":{"defaultMode":"default","keep":true},"disableAllHooks":false,"model":"disk"}"#,
    )
    .unwrap();
    fs::create_dir_all(home.join("workspace/.cac")).unwrap();
    fs::write(
        home.join("workspace/.cac/settings.json"),
        r#"{"model":"project"}"#,
    )
    .unwrap();
    fs::write(
        home.join("workspace/.cac/settings.local.json"),
        r#"{"model":"local"}"#,
    )
    .unwrap();
    let fiber = ctx
        .plugin(SettingsPlugin.with_startup_settings(startup), Some(paths))
        .await
        .unwrap();
    fiber.ready().await.unwrap();
    let engine = fiber
        .effective_config()
        .unwrap()
        .get::<Arc<SettingsEngine>>()
        .unwrap();
    engine
        .register_fields(Registration::new(
            "example",
            [
                FieldSpec::object("permissions").open(),
                FieldSpec::boolean("disableAllHooks"),
                FieldSpec::string("model"),
                FieldSpec::string("privateField").private(),
                FieldSpec::string("onlyOnDisk").readable_in([ConfigSource::User]),
            ],
        ))
        .unwrap();
    (fiber, Arc::clone(engine.as_ref()))
}

async fn desktop(ctx: &Context) -> Document {
    ctx.get::<UserGlobalSettings>()
        .unwrap()
        .call_async(|service, _| async move { service.read().await })
        .await
        .unwrap()
        .unwrap()
}

async fn view(engine: &SettingsEngine, workspace: &WorkspaceHandle) -> WorkspaceConfigView {
    let ConfigRead::Workspace(result) = engine.read_config(workspace, None).await.unwrap() else {
        panic!("expected workspace view")
    };
    result
}

#[tokio::test]
async fn startup_flags_project_public_fields_without_replacing_the_persistent_user_layer() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let startup = StartupSettings {
        enabled_sources: None,
        flag_document: Some(doc(json!({
            "permissions":{"defaultMode":"plan"},
            "disableAllHooks":true,
            "model":"temporary",
            "privateField":"private",
            "onlyOnDisk":"forbidden",
            "unregistered":"unregistered"
        }))),
    };
    assert!(startup.is_active());
    let (fiber, engine) = mount(&ctx, home, startup).await;
    let workspace = engine.bind_workspace(binding(home)).unwrap();
    let expected = doc(json!({
        "permissions":{"defaultMode":"plan","keep":true},
        "disableAllHooks":true,
        "model":"temporary"
    }));
    assert_eq!(view(&engine, &workspace).await.effective, expected);
    assert_eq!(desktop(&ctx).await, expected);
    let direct = engine.read_user(None).await.unwrap().values.unwrap();
    assert_eq!(direct["permissions"]["defaultMode"], "default");
    assert_eq!(direct["disableAllHooks"], json!(false));
    let models = ctx.get::<ModelProviderSettings>().unwrap();
    let user = models
        .call(|service, _| service.user_snapshot())
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(user, doc(json!({"model":"disk"})));
    let (additional, flags) = models
        .call(|service, _| service.startup_model_layers())
        .unwrap()
        .unwrap();
    assert!(additional.is_empty());
    assert_eq!(flags, doc(json!({"model":"temporary"})));

    let mut explicit = binding(home);
    explicit.flag_document = Some(doc(json!({"model":"explicit"})));
    let other = engine.bind_workspace(explicit).unwrap();
    assert_ne!(workspace, other);
    let view = view(&engine, &other).await;
    assert_eq!(view.effective["model"], "explicit");
    assert_eq!(view.effective["disableAllHooks"], json!(false));
    engine
        .apply_mutation(
            &workspace,
            WritableSource::User,
            SettingsMutation::Patch(doc(json!({"model":"saved"}))),
        )
        .await
        .unwrap();
    let saved: Value =
        serde_json::from_slice(&fs::read(home.join("user/settings.json")).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({
            "permissions":{"defaultMode":"default","keep":true},
            "disableAllHooks":false,
            "model":"saved"
        })
    );
    assert_eq!(desktop(&ctx).await, expected);
    engine.close_workspace(&other);
    engine.close_workspace(&workspace);
    fiber.retire().await.unwrap();
}

#[tokio::test]
async fn source_selection_is_an_upper_bound_for_bindings_and_model_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let startup = StartupSettings {
        enabled_sources: Some(vec![ConfigSource::Local, ConfigSource::Project]),
        flag_document: Some(doc(json!({"disableAllHooks":true}))),
    };
    let (fiber, engine) = mount(&ctx, home, startup).await;
    let workspace = engine.bind_workspace(binding(home)).unwrap();
    assert_eq!(
        view(&engine, &workspace).await.effective,
        doc(json!({"model":"local","disableAllHooks":true}))
    );
    assert_eq!(desktop(&ctx).await, doc(json!({"disableAllHooks":true})));
    let mut restricted = binding(home);
    restricted.enabled_sources = Some(vec![ConfigSource::User, ConfigSource::Project]);
    let restricted = engine.bind_workspace(restricted).unwrap();
    assert_eq!(
        view(&engine, &restricted).await.effective["model"],
        "project"
    );
    assert!(matches!(
        engine
            .read_config(&restricted, Some(ConfigSource::User))
            .await,
        Err(SettingsError::SourceDisabled {
            source: ConfigSource::User
        })
    ));
    assert!(matches!(
        engine
            .apply_mutation(
                &restricted,
                WritableSource::User,
                SettingsMutation::Patch(doc(json!({"model":"blocked"})))
            )
            .await,
        Err(SettingsError::SourceDisabled {
            source: ConfigSource::User
        })
    ));
    let models = ctx.get::<ModelProviderSettings>().unwrap();
    assert!(
        models
            .call(|service, _| service.user_snapshot())
            .unwrap()
            .unwrap()
            .is_none()
    );
    let file = ProjectModelSettings::resolve(&home.join("workspace")).unwrap();
    let local = models
        .call(|service, _| service.project_snapshot(&file))
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(local["model"], "local");
    assert!(matches!(
        models
            .call_async(|service, _| async move { service.lock_user().await.map(drop) })
            .await
            .unwrap(),
        Err(SettingsError::SourceDisabled {
            source: ConfigSource::User
        })
    ));
    engine.close_workspace(&restricted);
    engine.close_workspace(&workspace);
    fiber.retire().await.unwrap();
}

#[tokio::test]
async fn invalid_flag_contributes_no_rules_even_to_direct_layer_consumers() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let startup = StartupSettings {
        enabled_sources: Some(vec![ConfigSource::Project]),
        flag_document: Some(doc(json!({
            "permissions":{"allow":["Read"]},
            "disableAllHooks":"not a boolean",
            "model":"temporary"
        }))),
    };
    let (fiber, engine) = mount(&ctx, home, startup).await;
    let workspace = engine.bind_workspace(binding(home)).unwrap();
    let view = view(&engine, &workspace).await;
    assert_eq!(view.effective, doc(json!({"model":"project"})));
    let flag = view
        .layers
        .iter()
        .find(|l| l.source == ConfigSource::Flag)
        .unwrap();
    assert_eq!(flag.status, LayerStatus::Invalid);
    assert!(flag.values.is_none());
    assert!(
        view.diagnostics
            .iter()
            .any(|d| d.source == Some(ConfigSource::Flag) && d.path == "disableAllHooks")
    );
    assert!(desktop(&ctx).await.is_empty());
    let file = ProjectModelSettings::resolve(&home.join("workspace")).unwrap();
    let local = ctx
        .get::<ModelProviderSettings>()
        .unwrap()
        .call(|service, _| service.project_snapshot(&file))
        .unwrap()
        .unwrap();
    assert!(local.is_none());
    engine.close_workspace(&workspace);
    fiber.retire().await.unwrap();
}

#[test]
fn startup_only_accepts_file_sources_and_distinguishes_empty_from_absent() {
    assert!(!StartupSettings::default().is_active());
    let mut startup = StartupSettings {
        enabled_sources: Some(Vec::new()),
        flag_document: None,
    };
    assert!(startup.is_active());
    for source in [ConfigSource::Plugin, ConfigSource::Flag] {
        startup.enabled_sources = Some(vec![source]);
        assert!(
            PreparedPlugin::prepare(SettingsPlugin.with_startup_settings(startup.clone()), None)
                .is_err()
        );
    }
}

#[tokio::test]
async fn empty_file_filter_keeps_defaults_and_reprojects_flags_after_late_registration() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let startup = StartupSettings {
        enabled_sources: Some(Vec::new()),
        flag_document: Some(doc(json!({"lateSetting":"temporary"}))),
    };
    let (fiber, engine) = mount(&ctx, tmp.path(), startup).await;
    let workspace = engine.bind_workspace(binding(tmp.path())).unwrap();
    let before = view(&engine, &workspace).await;
    assert!(before.effective.is_empty());
    assert!(desktop(&ctx).await.is_empty());
    assert_eq!(
        engine.read_user(None).await.unwrap().values.unwrap()["model"],
        "disk"
    );
    engine
        .register_fields(Registration::new(
            "late-consumer",
            [
                FieldSpec::string("lateSetting"),
                FieldSpec::string("fallback").default_value("default"),
            ],
        ))
        .unwrap();
    assert_eq!(
        view(&engine, &workspace).await.effective,
        doc(json!({"lateSetting":"temporary","fallback":"default"}))
    );
    assert_eq!(desktop(&ctx).await, doc(json!({"lateSetting":"temporary"})));
    let mut invalid = binding(tmp.path());
    invalid.enabled_sources = Some(vec![ConfigSource::Flag]);
    assert!(matches!(
        engine.bind_workspace(invalid),
        Err(SettingsError::InvalidRequest(_))
    ));
    engine.close_workspace(&workspace);
    fiber.retire().await.unwrap();
}

#[tokio::test]
async fn model_flags_are_independent_of_disabled_file_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let flag = doc(
        json!({"provider":"temporary","enterprise":{"providers":{"temporary":{"mainModel":"flag"}}}}),
    );
    let (fiber, _) = mount(
        &ctx,
        home,
        StartupSettings {
            enabled_sources: Some(vec![ConfigSource::User]),
            flag_document: Some(flag.clone()),
        },
    )
    .await;
    let file = ProjectModelSettings::resolve(&home.join("workspace")).unwrap();
    ctx.get::<ModelProviderSettings>()
        .unwrap()
        .call(|service, _| {
            assert_eq!(
                service.startup_model_layers().unwrap(),
                (Document::new(), flag)
            );
            assert!(service.project_selectors(&file).unwrap().is_empty());
            assert!(service.project_snapshot(&file).unwrap().is_none());
        })
        .unwrap();
    fiber.retire().await.unwrap();
}
