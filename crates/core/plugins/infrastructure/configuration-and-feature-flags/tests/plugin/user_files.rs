use codeagent_plugin_configuration_and_feature_flags::{SettingsPlugin, settings::SettingsPaths};
use configuration_and_feature_flags_contracts::{
    services::{
        ConfigChanged, ConfigSchemaRegistry, ReviewSettingsChange, SettingsProvider,
        settings_events::{ChangeOrigin, ChangeTarget, SettingsChange},
    },
    settings::{ConfigRead, ConfigSource, FieldSpec, Registration, WorkspaceBinding},
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, PreparedPlugin, ResourceError, Runtime,
    sdk::FunctionPlugin,
};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    path::Path,
    process::Command,
    time::{Duration, UNIX_EPOCH},
};
use tokio::sync::mpsc;

fn json_file(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn settings_paths(root: &Path) -> SettingsPaths {
    SettingsPaths {
        home_dir: root.into(),
        user_dir: root.join("user"),
        additional_dir: None,
    }
}

async fn external_change(events: &mut mpsc::UnboundedReceiver<SettingsChange>, path: &Path) {
    let change = tokio::time::timeout(Duration::from_secs(12), events.recv())
        .await
        .expect("timed out waiting for the external settings event")
        .expect("listener is active");
    assert_eq!(
        change.target,
        ChangeTarget::SettingsLayer(ConfigSource::User)
    );
    assert_eq!(change.origin, ChangeOrigin::ExternalChange);
    assert_eq!(change.path, path);
}

#[tokio::test]
async fn restart_reviews_a_missing_user_file_before_changing_the_accepted_settings() {
    const ACCEPT_CHANGE: i32 = 0;
    const VETO_CHANGE: i32 = 2;
    for (decision, expected) in [(ACCEPT_CHANGE, "default"), (VETO_CHANGE, "accepted")] {
        let temp = tempfile::tempdir().unwrap();
        let paths = settings_paths(temp.path());
        fs::create_dir(&paths.user_dir).unwrap();
        let file = paths.user_dir.join("settings.json");
        fs::write(&file, r#"{"greeting":"accepted"}"#).unwrap();
        let physical = file.canonicalize().unwrap();
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let ctx = runtime.context();
        let (plugin, engine) = super::settings_support::mount(&ctx, paths).await;
        engine
            .register_fields(Registration::new(
                "greetings",
                [FieldSpec::string("greeting").default_value("default")],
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
        let read = || engine.read_config(&workspace, None);
        let ConfigRead::Workspace(initial) = read().await.unwrap() else {
            panic!()
        };
        assert_eq!(initial.effective["greeting"], "accepted");

        let (review, mut reviews) = mpsc::unbounded_channel();
        let (change, mut changes) = mpsc::unbounded_channel();
        let observer = FunctionPlugin::<()>::new("greeting-observer", move |ctx, _| {
            let (review, change) = (review.clone(), change.clone());
            async move {
                ctx.on(
                    Listener::<ReviewSettingsChange>::responder(move |_, event| {
                        let _ = review.send(event);
                        async move { Ok(Some(decision)) }
                    })
                    .options(ListenerOptions::global()),
                )?;
                ctx.on(Listener::<ConfigChanged>::observer_sync(move |_, event| {
                    let _ = change.send(event);
                    Ok(())
                })
                .options(ListenerOptions::global()))?;
                Ok::<_, ResourceError>(())
            }
        });
        let observer = ctx.plugin(observer, ()).await.unwrap();
        observer.ready().await.unwrap();
        fs::remove_file(&file).unwrap();
        plugin.restart().await.unwrap();
        assert!(
            !file.exists(),
            "re-applying Settings must leave deletion to the watcher"
        );
        external_change(&mut reviews, &physical).await;
        if decision == ACCEPT_CHANGE {
            external_change(&mut changes, &physical).await;
        } else {
            // Wait for any in-flight review before checking the vetoed snapshot.
            engine.refresh_external().await.unwrap();
            assert!(matches!(
                changes.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
        }
        let ConfigRead::Workspace(updated) = read().await.unwrap() else {
            panic!()
        };
        assert_eq!(updated.effective["greeting"], expected);
        plugin.restart().await.unwrap();
        assert!(!file.exists());
        observer.retire().await.unwrap();
        plugin.retire().await.unwrap();
    }
}

#[tokio::test]
async fn schema_export_preserves_unowned_files_before_any_workspace_is_bound() {
    for contents in [
        r#"{"greeting":"workspace value"}"#,
        r#"{"$comment":"custom schema","type":"object","properties":{}}"#,
        r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","additionalProperties":true,"properties":{},"type":"object"}"#,
        "{unfinished",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let paths = settings_paths(temp.path());
        fs::create_dir(&paths.user_dir).unwrap();
        let schema = paths.user_dir.join("settings.schema.json");
        fs::write(&schema, contents).unwrap();
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let (plugin, engine) = super::settings_support::mount(&runtime.context(), paths).await;
        plugin.ready().await.unwrap();
        assert_eq!(fs::read_to_string(&schema).unwrap(), contents);
        engine
            .register_fields(Registration::new(
                "greetings",
                [FieldSpec::string("greeting")],
            ))
            .unwrap();
        plugin.restart().await.unwrap();
        assert_eq!(fs::read_to_string(&schema).unwrap(), contents);
        plugin.retire().await.unwrap();
    }
}

#[tokio::test]
async fn schema_export_recovers_after_a_conflict_and_recognizes_its_output_on_cold_start() {
    let temp = tempfile::tempdir().unwrap();
    let paths = settings_paths(temp.path());
    fs::create_dir(&paths.user_dir).unwrap();
    let schema = paths.user_dir.join("settings.schema.json");
    fs::write(&schema, "user content").unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let (plugin, engine) = super::settings_support::mount(&ctx, paths.clone()).await;
    engine
        .register_fields(Registration::new(
            "greetings",
            [FieldSpec::string("greeting")],
        ))
        .unwrap();
    plugin.restart().await.unwrap();
    let saved = temp.path().join("original");
    fs::rename(&schema, &saved).unwrap();
    assert_eq!(fs::read_to_string(&saved).unwrap(), "user content");
    tokio::time::timeout(Duration::from_secs(12), async {
        while !schema.exists() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("export should retry once the occupied path is free");
    let generated = json_file(&schema);
    assert_eq!(
        generated["$comment"],
        "Generated by CodeAgent SettingsPlugin."
    );
    assert_eq!(
        generated["properties"]["greeting"]["type"],
        json!(["string", "null"])
    );
    plugin.retire().await.unwrap();
    let fresh = ctx.plugin(SettingsPlugin, Some(paths)).await.unwrap();
    fresh.ready().await.unwrap();
    assert_eq!(json_file(&schema)["properties"], json!({}));
    fs::write(&schema, "handwritten replacement").unwrap();
    fresh.restart().await.unwrap();
    assert_eq!(
        fs::read_to_string(&schema).unwrap(),
        "handwritten replacement"
    );
    fresh.retire().await.unwrap();
}

#[tokio::test]
async fn configured_directory_follows_late_registration_and_external_recreation() {
    // Exercise real process environment resolution without mutating other parallel tests.
    const ROOT: &str = "CODEAGENT_SETTINGS_USER_FILES_TEST_ROOT";
    let Some(root) = env::var_os(ROOT) else {
        let temp = tempfile::tempdir().unwrap();
        let status = Command::new(env::current_exe().unwrap())
            .args(["--exact", "user_files::configured_directory_follows_late_registration_and_external_recreation", "--nocapture"])
            .env(ROOT, temp.path())
            .env("USERPROFILE", temp.path())
            .env("HOME", temp.path())
            .env("CODEAGENT3_CONFIG_DIR", temp.path().join("profiles/custom"))
            .status().unwrap();
        assert!(status.success());
        return;
    };
    codeagent_plugin_environment_management::ensure_test_environment();
    let root = Path::new(&root);
    let user_dir = root.join("profiles/custom");
    assert!(!user_dir.exists());
    let schema = user_dir.join("settings.schema.json");
    let settings = user_dir.join("settings.json");
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let plugin = ctx
        .spawn(PreparedPlugin::prepare(SettingsPlugin, None).unwrap())
        .await
        .unwrap();
    plugin.ready().await.unwrap();
    assert_eq!(
        json_file(&settings),
        json!({"$schema": "./settings.schema.json"})
    );
    assert_eq!(json_file(&schema)["properties"], json!({}));
    assert!(!root.join(".cac.json").exists());
    assert!(!root.join(".cac").exists());
    let physical = settings.canonicalize().unwrap();

    let (send, mut events) = mpsc::unbounded_channel();
    let consumer = FunctionPlugin::<()>::new("late-consumer", move |ctx, _| {
        let send = send.clone();
        async move {
            ctx.get::<ConfigSchemaRegistry>()
                .map_err(io::Error::other)?
                .call(|registry, _| {
                    registry.register_fields(Registration::new(
                        "late-consumer",
                        [FieldSpec::string("lateGreeting").default_value("default greeting")],
                    ))
                })
                .map_err(io::Error::other)?
                .map_err(io::Error::other)?;
            ctx.on::<ConfigChanged>(
                Listener::observer_sync(move |_, change| {
                    let _ = send.send(change);
                    Ok(())
                })
                .options(ListenerOptions::global()),
            )
            .map_err(io::Error::other)?;
            Ok::<_, io::Error>(())
        }
    })
    .inject(InjectSpec::none().require::<ConfigSchemaRegistry>());
    let consumer = ctx
        .spawn(PreparedPlugin::prepare(consumer, ()).unwrap())
        .await
        .unwrap();
    consumer.ready().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while json_file(&schema)["properties"]["lateGreeting"]["type"] != json!(["string", "null"])
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("schema should follow the late plugin registration");
    assert_eq!(
        json_file(&settings),
        json!({"$schema": "./settings.schema.json"})
    );

    fs::remove_file(&settings).unwrap();
    external_change(&mut events, &physical).await;
    assert!(!settings.exists());
    let edit = r#"{ "$schema": "./custom.schema.json", "lateGreeting": "external value" }"#;
    fs::write(&settings, edit).unwrap();
    external_change(&mut events, &physical).await;
    let binding = WorkspaceBinding {
        root: root.into(),
        directory: root.into(),
        enabled_sources: Some(vec![ConfigSource::User]),
        flag_document: None,
    };
    let read = ctx
        .get::<SettingsProvider>()
        .unwrap()
        .call_async(|reader, _| async move {
            let workspace = reader.bind_workspace(binding).await?;
            reader.read_config(&workspace, None).await
        })
        .await
        .unwrap()
        .unwrap();
    let ConfigRead::Workspace(view) = read else {
        panic!("expected workspace settings")
    };
    assert_eq!(view.effective["lateGreeting"], "external value");
    assert!(!view.effective.contains_key("$schema"));

    let stamp = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    fs::File::options()
        .write(true)
        .open(&schema)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    consumer.restart().await.unwrap();
    plugin.restart().await.unwrap();
    assert_eq!(fs::metadata(&schema).unwrap().modified().unwrap(), stamp);
    assert_eq!(fs::read_to_string(&settings).unwrap(), edit);
    consumer.retire().await.unwrap();
    plugin.retire().await.unwrap();
}
