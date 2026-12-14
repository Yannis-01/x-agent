use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{SettingsEngine, SettingsPaths},
};
use configuration_and_feature_flags_contracts::{
    services::{
        ConfigChanged, ConfigSchemaRegistry, ReviewSettingsChange, SettingsProvider,
        settings_events::{ChangeOrigin, ChangeTarget, SettingsChange},
    },
    settings::{
        ConfigRead, ConfigSource, FieldSpec, Registration, SettingsError, SettingsMutation,
        WorkspaceBinding, WritableSource,
    },
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, PreparedPlugin, ResourceError, Runtime,
    sdk::FunctionPlugin,
};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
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

const TEST_ROOT: &str = "CODEAGENT_SETTINGS_USER_FILES_TEST_ROOT";

// Keep both the parent process and any real user configuration out of these tests.
fn isolated_test(root: &Path, name: &str) -> Command {
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.args(["--exact", &format!("user_files::{name}"), "--nocapture"])
        .current_dir(root)
        .env(TEST_ROOT, root)
        .env("USERPROFILE", root)
        .env("HOME", root)
        .env_remove("CODEAGENT3_SETTINGS_DIR")
        .env_remove("CODEAGENT3_CONFIG_DIR")
        .env_remove("CODEAGENT3_ADDITIONAL_ASSETS_DIR");
    cmd
}

#[tokio::test]
async fn configured_directory_follows_late_registration_and_external_recreation() {
    let Some(root) = env::var_os(TEST_ROOT) else {
        let temp = tempfile::tempdir().unwrap();
        let status = isolated_test(
            temp.path(),
            "configured_directory_follows_late_registration_and_external_recreation",
        )
        .env("CODEAGENT3_CONFIG_DIR", temp.path().join("profiles/custom"))
        .status()
        .unwrap();
        assert!(status.success());
        return;
    };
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

async fn check_split_settings(
    engine: &SettingsEngine,
    home: &Path,
    config_dir: &Path,
    settings_dir: &Path,
) {
    let user = settings_dir.join("settings.json");
    let project = home.join("project");
    fs::create_dir(&project).unwrap();
    engine
        .register_fields(Registration::new(
            "test-settings",
            [
                FieldSpec::string("greeting"),
                FieldSpec::string("localHint"),
                FieldSpec::string("projectHint"),
            ],
        ))
        .unwrap();
    let patch = |value| SettingsMutation::Patch(serde_json::from_value(value).unwrap());
    engine
        .write_user(patch(json!({"greeting":"direct","theme":"light"})), None)
        .await
        .unwrap();
    assert_eq!(json_file(&user)["greeting"], "direct");
    assert_eq!(json_file(&home.join(".cac.json"))["theme"], "light");
    assert!(!settings_dir.join(".cac.json").exists());
    let workspace = engine
        .bind_workspace(WorkspaceBinding {
            root: project.clone(),
            directory: project.clone(),
            enabled_sources: None,
            flag_document: None,
        })
        .unwrap();
    let read = || engine.read_config(&workspace, None);
    let ConfigRead::Workspace(initial) = read().await.unwrap() else {
        panic!("expected workspace settings")
    };
    assert_eq!(initial.effective["greeting"], "direct");
    assert_eq!(initial.effective["theme"], "light");
    assert_eq!(initial.effective["localHint"], "original");

    for (source, fields) in [
        (WritableSource::User, json!({"greeting":"workspace"})),
        (WritableSource::UserLocal, json!({"localHint":"updated"})),
        (WritableSource::Project, json!({"projectHint":"project"})),
    ] {
        engine
            .apply_mutation(&workspace, source, patch(fields))
            .await
            .unwrap();
    }
    assert_eq!(json_file(&user)["greeting"], "workspace");
    let global = engine.read_global(&workspace).await.unwrap();
    assert_eq!(global["greeting"], "workspace");
    assert!(!global.contains_key("localHint"));
    assert!(!global.contains_key("projectHint"));
    assert_eq!(
        json_file(&config_dir.join("settings.local.json"))["localHint"],
        "updated"
    );
    assert_eq!(
        json_file(&project.join(".cac/settings.json"))["projectHint"],
        "project"
    );
    assert!(!settings_dir.join("settings.local.json").exists());

    let mut events = engine.subscribe();
    fs::write(&user, r#"{"greeting":"external"}"#).unwrap();
    external_change(&mut events, &user.canonicalize().unwrap()).await;
    let ConfigRead::Workspace(reloaded) = read().await.unwrap() else {
        panic!("expected workspace settings")
    };
    assert_eq!(reloaded.effective["greeting"], "external");
    assert_eq!(
        engine.read_global(&workspace).await.unwrap()["greeting"],
        "external"
    );
    assert_eq!(
        json_file(&config_dir.join("settings.json")),
        json!({"greeting":"untouched"})
    );
    engine.close_workspace(&workspace);
}

async fn check_home_override(engine: &SettingsEngine, home: &Path, config: &Path) {
    engine
        .register_fields(Registration::new(
            "test-settings",
            [FieldSpec::string("hint")],
        ))
        .unwrap();
    let user = home.join(".cac/settings.json");
    let original = fs::read(&user).unwrap();
    let set =
        |value| SettingsMutation::Patch(serde_json::from_value(json!({"hint":value})).unwrap());
    for enabled_sources in [None, Some(vec![ConfigSource::Project, ConfigSource::Local])] {
        let workspace = engine
            .bind_workspace(WorkspaceBinding {
                root: home.into(),
                directory: home.into(),
                enabled_sources: enabled_sources.clone(),
                flag_document: None,
            })
            .unwrap();
        assert!(matches!(
            engine
                .apply_mutation(&workspace, WritableSource::Project, set("wrong"))
                .await,
            Err(SettingsError::InvalidTarget(_))
        ));
        if enabled_sources.is_none() {
            engine
                .apply_mutation(&workspace, WritableSource::UserLocal, set("user"))
                .await
                .unwrap();
        }
        engine
            .apply_mutation(&workspace, WritableSource::Local, set("project"))
            .await
            .unwrap();
        engine.close_workspace(&workspace);
    }
    assert_eq!(fs::read(user).unwrap(), original);
    assert_eq!(
        json_file(&home.join(".cac/settings.local.json"))["hint"],
        "project"
    );
    assert_eq!(
        json_file(&config.join("settings.local.json"))["hint"],
        "user"
    );
}

#[tokio::test]
async fn settings_directory_selects_only_the_user_settings_file() {
    const CASE: &str = "CODEAGENT_SETTINGS_USER_FILES_CASE";
    const CONFIG: &str = "config #1";
    const SETTINGS: &str = "custom/settings";
    let Some(root) = env::var_os(TEST_ROOT) else {
        for case in [
            "default",
            "empty",
            "same",
            "relative",
            "standalone",
            "split",
            "home",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let mut cmd = isolated_test(
                temp.path(),
                "settings_directory_selects_only_the_user_settings_file",
            );
            cmd.env(CASE, case);
            if !matches!(case, "default" | "standalone") {
                cmd.env("CODEAGENT3_CONFIG_DIR", temp.path().join(CONFIG));
            }
            if case != "default" {
                let value = match case {
                    "empty" => PathBuf::new(),
                    "relative" => PathBuf::from("relative"),
                    "same" => temp.path().join(CONFIG),
                    "home" => temp.path().join(".cac"),
                    _ => temp.path().join(SETTINGS),
                };
                cmd.env("CODEAGENT3_SETTINGS_DIR", value);
            }
            assert!(cmd.status().unwrap().success(), "case: {case}");
        }
        return;
    };

    let home = Path::new(&root);
    let case = env::var(CASE).unwrap();
    let config = home.join(match case.as_str() {
        "default" | "standalone" => ".cac",
        _ => CONFIG,
    });
    let custom = home.join(SETTINGS);
    let settings = custom.join("settings.json");
    let schema = config.join("settings.schema.json");
    let dir = env::var_os("CODEAGENT3_SETTINGS_DIR").map(PathBuf::from);
    let prepare =
        |paths| PreparedPlugin::prepare(SettingsPlugin::with_user_settings_dir(dir.clone()), paths);
    if case == "relative" {
        assert!(prepare(None).is_err());
        assert!(!config.exists());
        return;
    }
    if case == "split" {
        fs::create_dir(&config).unwrap();
        fs::write(config.join("settings.json"), r#"{"greeting":"untouched"}"#).unwrap();
        fs::write(
            config.join("settings.local.json"),
            r#"{"localHint":"original"}"#,
        )
        .unwrap();
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let plugin = ctx.spawn(prepare(None).unwrap()).await.unwrap();
    plugin.ready().await.unwrap();
    assert_eq!(json_file(&schema)["properties"], json!({}));
    if case == "home" {
        let engine = plugin
            .effective_config()
            .unwrap()
            .get::<Arc<SettingsEngine>>()
            .unwrap();
        check_home_override(&engine, home, &config).await;
    } else if matches!(case.as_str(), "standalone" | "split") {
        assert_eq!(
            json_file(&settings)["$schema"],
            url::Url::from_file_path(&schema).unwrap().as_str()
        );
        assert!(!custom.join("settings.schema.json").exists());
        if case == "split" {
            let engine = plugin
                .effective_config()
                .unwrap()
                .get::<Arc<SettingsEngine>>()
                .unwrap();
            check_split_settings(&engine, home, &config, &custom).await;
            plugin.restart().await.unwrap();
            assert_eq!(json_file(&settings), json!({"greeting":"external"}));
        } else {
            assert!(!config.join("settings.json").exists());
        }
    } else {
        assert_eq!(
            json_file(&config.join("settings.json")),
            json!({"$schema":"./settings.schema.json"})
        );
    }
    plugin.retire().await.unwrap();
    if case == "standalone" {
        let explicit = settings_paths(home);
        let file = explicit.user_dir.join("settings.json");
        let plugin = ctx.spawn(prepare(Some(explicit)).unwrap()).await.unwrap();
        plugin.ready().await.unwrap();
        assert_eq!(
            json_file(&file),
            json!({"$schema":"./settings.schema.json"})
        );
        plugin.retire().await.unwrap();
    }
}
