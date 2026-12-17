use codeagent_plugin_configuration_and_feature_flags::{
    ConfigManager, ProfilePlugin, ProfileService, PublishedProfile, UpdatePolicy,
};
use cordis_plugin_sdk::{Context, FiberState, PreparedPlugin, Runtime, Service};
use std::sync::Arc;

#[path = "plugin/feature_flags.rs"]
mod feature_flags;
#[path = "plugin/remote_settings.rs"]
mod remote_settings;
#[path = "plugin/settings_review.rs"]
mod settings_review;
#[path = "support/settings.rs"]
mod settings_support;
#[path = "plugin/startup_settings.rs"]
mod startup_settings;
#[path = "plugin/user_files.rs"]
mod user_files;

fn published_service<S: Service>(context: &Context) -> Arc<S> {
    let service = context.get::<S>().unwrap();
    Arc::clone(service.trace(context.clone()).original())
}

#[tokio::test]
async fn one_settings_plugin_serves_two_workspaces_and_retires_all_published_ports() {
    use codeagent_plugin_configuration_and_feature_flags::settings::{
        SettingsPaths, WorkspaceBinding, catalog::SchemaKind,
    };
    use configuration_and_feature_flags_contracts::services::{
        ConfigSchemaRegistry, SettingsProvider, SettingsWriter,
    };
    use configuration_and_feature_flags_contracts::settings::*;
    let tmp = tempfile::tempdir().unwrap();
    let paths = SettingsPaths {
        home_dir: tmp.path().into(),
        user_dir: tmp.path().join("u"),
        additional_dir: None,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (fiber, engine) = settings_support::mount(&ctx, paths).await;
    let registry = published_service::<ConfigSchemaRegistry>(&ctx);
    let reader = published_service::<SettingsProvider>(&ctx);
    let writer = published_service::<SettingsWriter>(&ctx);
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
    let service = published_service::<ProfileService>(&ctx);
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
    let service = published_service::<ProfileService>(&ctx);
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

#[tokio::test]
async fn workspace_free_user_api_path_segments_and_for_owner_views() {
    use codeagent_plugin_configuration_and_feature_flags::settings::{
        SettingsPaths, WorkspaceBinding,
    };
    use configuration_and_feature_flags_contracts::services::{
        ConfigSchemaRegistry, SettingsProvider, SettingsWriter,
    };
    use configuration_and_feature_flags_contracts::settings::*;
    use serde_json::json;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let user_dir = tmp.path().join("user");
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::create_dir_all(&project).unwrap();

    // Pre-populate ~/.cac.json with MCP sibling keys under a dotted project path.
    std::fs::write(
        home.join(".cac.json"),
        r#"{"projects":{"D:/Projects/my.repo":{"mcpServers":{"fs":{"command":"npx"}}}}}"#,
    )
    .unwrap();

    let paths = SettingsPaths {
        home_dir: home.clone(),
        user_dir: user_dir.clone(),
        additional_dir: None,
    };
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (fiber, _engine) = settings_support::mount(&ctx, paths).await;
    let registry = published_service::<ConfigSchemaRegistry>(&ctx);
    let reader = published_service::<SettingsProvider>(&ctx);
    let writer = published_service::<SettingsWriter>(&ctx);

    registry
        .register_fields(
            Registration::new(
                "auth",
                [
                    FieldSpec::string("secret").private(),
                    FieldSpec::object("env").open(),
                    FieldSpec::array("tags"),
                ],
            )
            .with_public_projection("auth/redact", |doc| {
                if let Some(SettingsValue::Object(env)) = doc.get_mut("env") {
                    env.insert("TOKEN".into(), json!("***").into());
                }
            }),
        )
        .unwrap();

    // Workspace-free write_user + SetPath preserves sibling keys and handles dotted path keys.
    let auth_writer = writer.for_owner("auth");
    let mut trust_doc = Document::new();
    trust_doc.insert("hasTrustDialogAccepted".into(), SettingsValue::from(true));
    auth_writer
        .write_user(
            SettingsMutation::Edits(vec![
                SettingsEdit::SetPath {
                    segments: vec![
                        "projects".into(),
                        "D:/Projects/my.repo".into(),
                        "hasTrustDialogAccepted".into(),
                    ],
                    value: json!(true).into(),
                },
                SettingsEdit::Set {
                    path: "secret".into(),
                    value: json!("top-secret").into(),
                },
                SettingsEdit::Set {
                    path: "env.TOKEN".into(),
                    value: json!("xyz").into(),
                },
                SettingsEdit::Set {
                    path: "tags".into(),
                    value: json!(["a", "b"]).into(),
                },
            ]),
            None,
        )
        .await
        .unwrap();

    // Verify public vs owner vs non-owner read_user without binding any workspace.
    let public_user = reader.read_user().await.unwrap();
    let public_vals = public_user.values.as_ref().unwrap();
    assert!(!public_vals.contains_key("secret"));
    assert_eq!(public_vals["env"]["TOKEN"], "***");
    assert_eq!(
        public_vals["projects"]["D:/Projects/my.repo"]["hasTrustDialogAccepted"],
        true
    );
    assert_eq!(
        public_vals["projects"]["D:/Projects/my.repo"]["mcpServers"]["fs"]["command"],
        "npx"
    );

    let owner_user = reader.for_owner("auth").read_user().await.unwrap();
    let owner_vals = owner_user.values.as_ref().unwrap();
    assert_eq!(owner_vals["secret"], "top-secret");
    assert_eq!(owner_vals["env"]["TOKEN"], "xyz");

    let other_user = reader.for_owner("other").read_user().await.unwrap();
    let other_vals = other_user.values.as_ref().unwrap();
    assert!(!other_vals.contains_key("secret"));
    assert_eq!(other_vals["env"]["TOKEN"], "***");

    // Verify RemovePath removes only the target entry and SetPath replaces arrays rather than appending.
    auth_writer
        .write_user(
            SettingsMutation::Edits(vec![
                SettingsEdit::RemovePath {
                    segments: vec![
                        "projects".into(),
                        "D:/Projects/my.repo".into(),
                        "hasTrustDialogAccepted".into(),
                    ],
                },
                SettingsEdit::SetPath {
                    segments: vec!["tags".into()],
                    value: json!(["only-one"]).into(),
                },
            ]),
            None,
        )
        .await
        .unwrap();
    let after_remove = reader.read_user().await.unwrap().values.unwrap();
    assert!(
        after_remove["projects"]["D:/Projects/my.repo"]
            .get("hasTrustDialogAccepted")
            .is_none()
    );
    assert_eq!(
        after_remove["projects"]["D:/Projects/my.repo"]["mcpServers"]["fs"]["command"],
        "npx"
    );
    assert_eq!(after_remove["tags"], json!(["only-one"]));

    // Bind a workspace and verify apply_mutation + for_owner read_config.
    let ws = reader
        .bind_workspace(WorkspaceBinding {
            root: project.clone(),
            directory: project.clone(),
            enabled_sources: None,
            flag_document: None,
        })
        .await
        .unwrap();
    auth_writer
        .apply_mutation(
            &ws,
            WritableSource::Local,
            SettingsMutation::Edits(vec![SettingsEdit::Set {
                path: "secret".into(),
                value: json!("local-secret").into(),
            }]),
        )
        .await
        .unwrap();
    let ConfigRead::Workspace(public_ws) = reader.read_config(&ws, None).await.unwrap() else {
        panic!();
    };
    assert!(!public_ws.effective.contains_key("secret"));
    assert_eq!(public_ws.effective["env"]["TOKEN"], "***");

    let ConfigRead::Workspace(owner_ws) = reader
        .for_owner("auth")
        .read_config(&ws, None)
        .await
        .unwrap()
    else {
        panic!();
    };
    assert_eq!(owner_ws.effective["secret"], "local-secret");
    assert_eq!(owner_ws.effective["env"]["TOKEN"], "xyz");

    drop(ws);
    fiber.dispose().await.unwrap();
}
