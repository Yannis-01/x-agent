use super::*;
use crate::service::builtin_runtime::BuiltinRuntime;
use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{SettingsEngine, SettingsPaths},
};
use codeagent_plugin_model_custom::{CustomModelPlugin, CustomModelPluginConfig, CustomModels};
use codeagent_plugin_session_management::storage::SqliteStore;
use configuration_and_feature_flags_contracts::services::SettingsProvider;
use cordis_rs::Service;
use core_contracts::{ModelRef, PluginId};
use model_access_contracts::services::LlmRuntime;
use std::{collections::BTreeMap, fs, io, path::Path as FsPath, sync::Arc};

const TOKEN: &str = "provider-test-launcher";

async fn mount_settings(
    runtime: &mut BuiltinRuntime,
    home: &FsPath,
    startup: Option<&[u8]>,
) -> (Arc<ProviderManagement>, Arc<SettingsEngine>) {
    let user_dir = home.join("user");
    if let Some(bytes) = startup {
        fs::create_dir_all(&user_dir).unwrap();
        fs::write(user_dir.join("settings.json"), bytes).unwrap();
    }
    let fiber = runtime
        .mount_handle(
            PluginId::from(SettingsProvider::NAME),
            SettingsPlugin,
            Some(SettingsPaths {
                user_dir,
                home_dir: home.to_owned(),
                additional_dir: None,
            }),
        )
        .await
        .unwrap();
    let engine = fiber
        .effective_config()
        .unwrap()
        .get::<Arc<SettingsEngine>>()
        .unwrap();
    let settings = runtime.context().get::<ModelProviderSettings>().unwrap();
    let document = settings
        .call(|service, _| service.user_snapshot())
        .unwrap()
        .unwrap()
        .unwrap_or_default();
    let management = ProviderManagement::new(settings, document).unwrap();
    (Arc::new(management), Arc::clone(engine.as_ref()))
}

#[tokio::test]
async fn project_selectors_fall_back_to_shared_settings_without_exposing_providers() {
    use codeagent_plugin_model_custom::ProjectModelSnapshots;
    use core_contracts::ModelAdapter;

    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("repo");
    fs::create_dir_all(root.join(".cac")).unwrap();
    fs::write(
        root.join(".cac/settings.json"),
        r#"{"provider":"shared-provider","model":"shared","enterprise":{"providers":{"ignored":{"mainModel":"ignored"}}}}"#,
    )
    .unwrap();
    let local = root.join(".cac/settings.local.json");
    let mut runtime = BuiltinRuntime::new();
    let (management, _engine) = mount_settings(&mut runtime, home.path(), None).await;
    let catalog = runtime
        .mount_service::<_, LlmRuntime>(
            codeagent_plugin_cac_llm::CacLlmPlugin,
            ModelRef {
                provider_id: None,
                model_id: String::new(),
            },
        )
        .await
        .unwrap();
    let custom = runtime
        .mount_service::<_, CustomModels>(
            CustomModelPlugin,
            CustomModelPluginConfig::from_registrations(Vec::new()),
        )
        .await
        .unwrap();
    let connections = crate::service::SETTINGS_MODEL_CONNECTIONS;
    custom.bind_project_snapshots(Arc::new(ProjectModelSnapshots::new(
        None,
        connections.connect,
        connections.decrypt,
        connections.profile_available,
    )));
    let scope = ModelRouteScope::new("local-user", Some("project".into()));
    let load = || {
        custom.load_project_settings(
            &catalog,
            &management.published_settings(),
            &scope,
            root.to_str().unwrap(),
            |path| {
                ProjectModelSettings::resolve(path)
                    .and_then(|file| management.project_document(Some(&file)))
                    .map_err(io::Error::other)
            },
        )
    };
    load().unwrap();
    assert_eq!(
        custom.project_default(&scope).unwrap(),
        Some(ModelRef {
            provider_id: Some("shared-provider".into()),
            model_id: "shared".into()
        })
    );
    fs::write(
        &local,
        "\u{feff}// project\n{\"provider\":\"existing\",\"model\":\"chosen\",\"other\":true}",
    )
    .unwrap();
    load().unwrap();
    let selected = ModelRef {
        provider_id: Some("existing".into()),
        model_id: "chosen".into(),
    };
    assert_eq!(
        custom.project_default(&scope).unwrap(),
        Some(selected.clone())
    );
    for sibling in [
        ModelRouteScope::new("local-user", Some("sibling".into())),
        ModelRouteScope::new("another-user", Some("project".into())),
    ] {
        assert_eq!(custom.project_default(&sibling).unwrap(), None);
    }
    // The route carries a scope digest. A matching project adapter must still
    // accept call defaults, while a superseded route must be rejected.
    use model_providers_contracts::model_defaults::ModelCallDefaultsReader;
    let publish = |url: &str| {
        fs::write(
            &local,
            serde_json::json!({
                "provider":"existing","model":"chosen",
                "enterprise":{"providers":{"existing":{
                    "protocol":"openai","apiKey":"fixture","apiBaseUrl":url,"mainModel":"chosen"
                }}}
            })
            .to_string(),
        )
        .unwrap();
        load().unwrap();
        catalog.resolve_for(&scope, &selected).unwrap().identity()
    };
    let old = publish("https://first.test/v1");
    custom.get(&selected, Some(&scope), &old).await.unwrap();
    let new = publish("https://second.test/v1");
    assert!(custom.get(&selected, Some(&scope), &old).await.is_err());
    custom.get(&selected, Some(&scope), &new).await.unwrap();
    fs::write(&local, r#"{"model":false}"#).unwrap();
    assert!(load().is_err());
    assert_eq!(custom.project_default(&scope).unwrap(), Some(selected));
    fs::remove_file(local).unwrap();
    load().unwrap();
    assert_eq!(
        custom.project_default(&scope).unwrap(),
        Some(ModelRef {
            provider_id: Some("shared-provider".into()),
            model_id: "shared".into()
        })
    );
}

#[tokio::test]
async fn catalog_includes_unavailable_settings_rows_without_defaults_or_legacy_entries() {
    use codeagent_plugin_cac_llm::{CatalogConfig, CatalogPlugin, ProviderRegistration};
    use codeagent_plugin_model_custom::CustomSettings;
    use codeagent_plugin_model_providers::LoopbackModelProvider;

    let directory = tempfile::tempdir().unwrap();
    let startup = br#"{
        "providers":{"legacy":{"models":{"legacy-model":{}}}},
        "enterprise":{"providers":{
            "ready":{"mainModel":"stale"},
            "disabled":{"mainModel":"user-disabled","disabled":true},
            "no-codec":{"mainModel":"unknown-model","protocol":"unregistered-fixture"},
            "no-endpoint":{"mainModel":"test"},
            "no-key":{"mainModel":"test","apiBaseUrl":"https://provider.example/v1"},
            "no-model":{"smallModel":"unused","apiBaseUrl":"https://provider.example/v1"}
        }}
    }"#;
    let project = br#"{
        "providers":{"no-endpoint":{"models":{"hidden-project-model":{}}}},
        "enterprise":{"providers":{
            "disabled":{"mainModel":"project-disabled","disabled":true}
        }}
    }"#;
    let mut runtime = BuiltinRuntime::new();
    let (management, _) = mount_settings(&mut runtime, directory.path(), Some(startup)).await;
    let scope = ModelRouteScope::new("local-user", Some("project".into()));
    management
        .publish_project(&scope, Some(project), || Ok(()))
        .unwrap();
    assert!(
        management
            .publish_project(&scope, None, || Err(io::Error::other("fixture rollback")))
            .is_err()
    );
    assert_eq!(
        management
            .published_settings()
            .probe_unavailable_reason(None, "no-codec"),
        "PROTOCOL_PROFILE_UNREGISTERED"
    );
    assert_eq!(
        management
            .published_settings()
            .probe_unavailable_reason(None, "no-model"),
        "provider_missing_model"
    );
    assert_eq!(
        management
            .published_settings()
            .probe_unavailable_reason(None, "no-key"),
        "provider_missing_credential"
    );
    assert_eq!(
        management
            .published_settings()
            .probe_unavailable_reason(Some(&scope), "disabled"),
        "provider_disabled"
    );
    assert_eq!(
        management
            .published_settings()
            .probe_unavailable_reason(Some(&scope), "no-endpoint"),
        "provider_not_found"
    );

    let store = SqliteStore::open_in_memory().unwrap();
    store
        .create_workspace(
            "project",
            "local-user",
            directory.path().to_str().unwrap(),
            "policy",
            "now",
        )
        .unwrap();
    let mut state = ServerState::with_storage(store);
    state.auth_token = Some(TOKEN.into());
    let provider = LoopbackModelProvider::new(
        ([127, 0, 0, 1], 8081).into(),
        "ready-model",
        Some("fixture-secret"),
    )
    .unwrap();
    let catalog = runtime
        .mount_service::<_, LlmRuntime>(
            CatalogPlugin::default(),
            CatalogConfig {
                default: ModelRef {
                    provider_id: Some("ready".into()),
                    model_id: "ready-model".into(),
                },
                providers: vec![ProviderRegistration {
                    id: "ready".into(),
                    name: "Ready".into(),
                    models: [("ready-model".into(), provider)].into(),
                }],
            },
        )
        .await
        .unwrap();
    state.bind_model_catalog(catalog);
    let (_, registrations) = CustomSettings::parse(
        Some(
            br#"{"enterprise":{"providers":{"custom-ready":{
            "apiBaseUrl":"https://provider.example/v1","apiKey":"fixture-secret",
            "mainModel":"custom-model"
        }}}}"#,
        ),
        None,
    )
    .unwrap()
    .prepare_models_with_request_options(
        |_, url, key, _| Ok(Arc::new(HttpsModelGateway::new(url, key)?)),
        |_| unreachable!("this fixture uses a plain credential"),
        false,
        false,
        |_| true,
    )
    .unwrap()
    .unwrap();
    runtime
        .mount_service::<_, CustomModels>(
            CustomModelPlugin,
            CustomModelPluginConfig::from_registrations(registrations).with_http(
                management.http_config(
                    Arc::new(ModelWorkspaceAccess((&state).into())),
                    crate::service::SETTINGS_MODEL_CONNECTIONS,
                    Arc::new(|| None),
                ),
            ),
        )
        .await
        .unwrap();
    state.bind_lifecycle_context(runtime.context());
    assert!(Arc::ptr_eq(
        &state.model_provider_settings().unwrap().unwrap(),
        &management.published_settings(),
    ));
    let (snapshot, declared) = state
        .model_catalog_reader()
        .model_catalog_snapshot(None)
        .await
        .unwrap();
    let user = crate::ModelCatalogReader::catalog_read(snapshot, declared);
    assert_eq!(
        user.defaults,
        BTreeMap::from([
            ("ready".to_owned(), "ready-model".to_owned()),
            ("custom-ready".to_owned(), "custom-model".to_owned()),
        ])
    );
    let ready = user
        .providers
        .iter()
        .find(|provider| provider.id == "ready")
        .unwrap();
    assert!(!ready.custom);
    assert_eq!(ready.model_ids, vec!["ready-model"]);
    let custom = user
        .providers
        .iter()
        .find(|provider| provider.id == "custom-ready")
        .unwrap();
    assert!(custom.custom);
    assert_eq!(custom.model_ids, vec!["custom-model"]);
    let declared = |id: &str| user.declared.get(id).unwrap();
    assert_eq!(declared("disabled").model_ids, vec!["user-disabled"]);
    assert_eq!(
        declared("disabled").unavailable,
        codeagent_plugin_model_selection::DeclaredUnavailable::Disabled
    );
    assert_eq!(
        declared("no-codec").unavailable,
        codeagent_plugin_model_selection::DeclaredUnavailable::Other
    );
    assert_eq!(
        declared("no-endpoint").unavailable,
        codeagent_plugin_model_selection::DeclaredUnavailable::Other
    );
    assert_eq!(
        declared("no-key").unavailable,
        codeagent_plugin_model_selection::DeclaredUnavailable::MissingCredential
    );
    assert!(!user.declared.contains_key("legacy"));
    assert_eq!(
        declared("no-model").unavailable,
        codeagent_plugin_model_selection::DeclaredUnavailable::MissingModel
    );
    // The catalog retains unavailable declarations for diagnostics. A small
    // model alone does not create a selectable route or deployment default.
    assert!(declared("no-model").model_ids.is_empty());
    assert!(
        user.providers
            .iter()
            .all(|p| p.id != "no-model" || p.model_ids.is_empty())
    );
    assert!(!user.defaults.contains_key("no-model"));

    let project_scope = ModelRouteScope::new("local-user", Some("project".into()));
    let (snapshot, declared) = state
        .model_catalog_reader()
        .model_catalog_snapshot(Some(project_scope))
        .await
        .unwrap();
    let project = crate::ModelCatalogReader::catalog_read(snapshot, declared);
    assert_eq!(project.defaults, user.defaults);
    let disabled = project.declared.get("disabled").unwrap();
    assert_eq!(disabled.model_ids, vec!["project-disabled"]);
    assert_eq!(
        disabled.unavailable,
        codeagent_plugin_model_selection::DeclaredUnavailable::Disabled
    );
    assert!(!project.declared.contains_key("no-endpoint"));

    runtime.unmount(&CustomModels::NAME.into()).await.unwrap();
    assert!(state.model_provider_settings().unwrap().is_none());

    runtime.shutdown().await.unwrap();
}

#[test]
fn standalone_catalog_falls_back_for_an_unregistered_directory() {
    let store = SqliteStore::open_in_memory().unwrap();
    let state = ServerState::with_storage(store.clone());
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path().to_str().unwrap();
    let resolve = |workspace| {
        crate::model_scope::authorize_model_catalog_scope(&state, None, workspace, Some(directory))
    };
    assert!(resolve(None).unwrap().is_none());
    assert!(matches!(
        crate::model_scope::launcher_catalog_scope(&(&state).into(), directory),
        Ok(crate::model_scope::CatalogScopeResolution::Resolved(None))
    ));
    assert!(matches!(
        resolve(Some("missing")),
        Err(crate::model_scope::ModelScopeError::WorkspaceNotFound)
    ));

    for (id, owner) in [("one", "owner-one"), ("two", "owner-two")] {
        store
            .create_workspace(id, owner, directory, "policy", "now")
            .unwrap();
    }
    assert!(matches!(
        resolve(None),
        Err(crate::model_scope::ModelScopeError::WorkspaceNotFound)
    ));
}
