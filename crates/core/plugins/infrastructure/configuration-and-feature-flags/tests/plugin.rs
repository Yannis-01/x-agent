use codeagent_plugin_configuration_and_feature_flags::{
    ConfigManager, ProfilePlugin, ProfileService, PublishedProfile, UpdatePolicy,
};
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use cordis_plugin_sdk::{FiberState, PreparedPlugin, Runtime};
use std::sync::Arc;

#[path = "plugin/settings_review.rs"]
mod settings_review;

#[tokio::test]
async fn one_settings_plugin_serves_two_workspaces_and_retires_all_published_ports() {
    use codeagent_plugin_configuration_and_feature_flags::{
        SettingsPlugin,
        settings::{SettingsEngine, SettingsPaths, WorkspaceBinding, catalog::SchemaKind},
    };
    use configuration_and_feature_flags_contracts::services::{
        ConfigSchemaRegistry, SettingsProvider, SettingsWriter,
    };
    use configuration_and_feature_flags_contracts::settings::*;
    let tmp = tempfile::tempdir().unwrap();
    let engine = Arc::new(SettingsEngine::new(SettingsPaths {
        home_dir: tmp.path().into(),
        user_dir: tmp.path().join("u"),
        additional_dir: None,
    }));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(SettingsPlugin, engine.clone()).unwrap())
        .await
        .unwrap();
    let registry = ctx
        .reflect()
        .get::<ConfigSchemaRegistry>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let reader = ctx
        .reflect()
        .get::<SettingsProvider>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let writer = ctx
        .reflect()
        .get::<SettingsWriter>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let binding = |root: std::path::PathBuf, flag_document| {
        std::fs::create_dir_all(&root).unwrap();
        WorkspaceBinding {
            root: root.clone(),
            directory: root,
            enabled_sources: Some(vec![]),
            flag_document,
        }
    };
    let input_a = binding(tmp.path().join("a"), None);
    let (a, other_a) = tokio::join!(
        reader.bind_workspace(input_a.clone()),
        reader.bind_workspace(input_a),
    );
    let (a, other_a) = (a.unwrap(), other_a.unwrap());
    assert_eq!(*a, *other_a);
    drop(other_a);
    let b = reader
        .bind_workspace(binding(
            tmp.path().join("b"),
            Some(serde_json::from_str(r#"{"storedSample":"override"}"#).unwrap()),
        ))
        .await
        .unwrap();
    for kind in [SchemaKind::Layer, SchemaKind::Effective] {
        let schema = engine.schema(kind);
        assert_eq!(schema["properties"], serde_json::json!({}));
        assert_eq!(schema["additionalProperties"], kind == SchemaKind::Layer);
    }
    let registration = Registration::new(
        "example",
        [FieldSpec::string("sample").stored_at("storedSample")],
    );
    registry.register_fields(registration.clone()).unwrap();
    let layer = engine.schema(SchemaKind::Layer);
    assert_eq!(
        layer["properties"]["storedSample"]["type"],
        serde_json::json!(["string", "null"])
    );
    assert!(layer["properties"].get("sample").is_none());
    let effective = engine.schema(SchemaKind::Effective);
    assert_eq!(effective["properties"]["sample"]["type"], "string");
    assert!(effective["properties"].get("storedSample").is_none());
    let ConfigRead::Workspace(a_view) = reader.read_config(&a, None).await.unwrap() else {
        panic!()
    };
    let ConfigRead::Workspace(b_view) = reader.read_config(&b, None).await.unwrap() else {
        panic!()
    };
    assert!(a_view.effective.is_empty());
    assert_eq!(b_view.effective["sample"], "override");
    let closed = (*a).clone();
    drop(a);
    assert!(matches!(
        reader.read_config(&closed, None).await,
        Err(SettingsError::UnknownWorkspace)
    ));
    fiber.dispose().await.unwrap();
    assert!(ctx.get::<SettingsProvider>().is_err());
    assert!(registry.register_fields(registration).is_err());
    assert!(matches!(
        reader.read_config(&b, None).await,
        Err(SettingsError::Unavailable(_))
    ));
    assert!(matches!(
        writer
            .write_fields(
                &b,
                WriteFields::patch(
                    WritableSource::User,
                    LayerHash::from_bytes([0; 32]),
                    Document::new()
                )
            )
            .await,
        Err(SettingsError::Unavailable(_))
    ));
}

#[tokio::test]
async fn observes_the_original_profile_publication_until_retirement() {
    let mut manager = ConfigManager::new();
    let before = manager.current();
    let publication = PublishedProfile::new(before.clone());
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let plugin = PreparedPlugin::prepare(ProfilePlugin::new(), publication.clone()).unwrap();
    let fiber = ctx.spawn(plugin).await.unwrap();
    assert_eq!(fiber.state().state, FiberState::Active);
    let service = ctx
        .reflect()
        .get::<ProfileService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&service.current().unwrap(), &before));

    let later = manager
        .apply(
            "test",
            "rate_limit: { token_bucket_capacity: 21 }",
            UpdatePolicy::HotUpdate,
        )
        .unwrap()
        .snapshot;
    publication.publish(later.clone());
    assert!(Arc::ptr_eq(&service.current().unwrap(), &later));
    let rates = service.rate_limits_since(before.revision).unwrap();
    assert_eq!(rates.revision, later.revision);
    assert_eq!(rates.changes.unwrap().len(), 1);

    fiber.dispose().await.unwrap();
    assert!(ctx.get::<ProfileService>().is_err());
    assert!(service.current().is_none());
    assert!(service.rate_limits_since(before.revision).is_none());
}

#[tokio::test]
async fn publication_identity_is_bound_to_the_actual_channel_not_its_snapshot() {
    use configuration_and_feature_flags_contracts::services::ProfileView;
    let mut manager = ConfigManager::new();
    let original = manager.current();
    let publication = PublishedProfile::new(original.clone());
    let genuine = ProfileView::from(&publication);
    let (_unrelated, receiver) = tokio::sync::watch::channel(original.clone());
    let unrelated = ProfileView::new(receiver);
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(ProfilePlugin, publication.clone()).unwrap())
        .await
        .unwrap();
    let service = ctx
        .reflect()
        .get::<ProfileService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&genuine.current(), &unrelated.current()));
    assert!(service.owns_publication(genuine.clone()));
    assert!(!service.owns_publication(unrelated.clone()));
    let mut updates = genuine.subscribe();
    let next = manager
        .apply(
            "test",
            "rate_limit: { token_bucket_capacity: 23 }",
            UpdatePolicy::HotUpdate,
        )
        .unwrap()
        .snapshot;
    publication.publish(next.clone());
    updates.changed().await.unwrap();
    assert!(Arc::ptr_eq(&updates.borrow(), &next));
    assert!(Arc::ptr_eq(&unrelated.current(), &original));
    assert!(!genuine.subscribe().has_changed().unwrap());
    fiber.dispose().await.unwrap();
}
