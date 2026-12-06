use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{SettingsEngine, SettingsPaths},
};
use configuration_and_feature_flags_contracts::{
    services::{
        ConfigChanged, ConfigSchemaRegistry, SettingsProvider,
        settings_events::{ChangeOrigin, ChangeTarget, SettingsChange},
    },
    settings::{ConfigRead, ConfigSource, FieldSpec, Registration, WorkspaceBinding},
};
use cordis_plugin_sdk::{
    InjectSpec, Listener, ListenerOptions, PreparedPlugin, Runtime, sdk::FunctionPlugin,
};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};
use tokio::sync::mpsc;

fn json_file(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

async fn external_change(events: &mut mpsc::UnboundedReceiver<SettingsChange>, path: &Path) {
    let change = tokio::time::timeout(Duration::from_secs(12), events.recv())
        .await
        .expect("watcher should publish without a prior read or manual refresh")
        .expect("listener is active");
    assert_eq!(
        change.target,
        ChangeTarget::SettingsLayer(ConfigSource::User)
    );
    assert_eq!(change.origin, ChangeOrigin::ExternalChange);
    assert_eq!(change.path, path);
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
    let root = Path::new(&root);
    let paths = SettingsPaths::from_env().unwrap();
    assert_eq!(paths.user_dir, root.join("profiles/custom"));
    assert!(!paths.user_dir.exists());
    let schema = paths.user_dir.join("settings.schema.json");
    let settings = paths.user_dir.join("settings.json");
    let engine = Arc::new(SettingsEngine::new(paths));
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let plugin = ctx
        .spawn(PreparedPlugin::prepare(SettingsPlugin, engine).unwrap())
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
