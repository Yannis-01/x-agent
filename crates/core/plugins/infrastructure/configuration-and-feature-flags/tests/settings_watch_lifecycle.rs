use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{ChangeFuture, ChangeHook, SettingsEngine, SettingsPaths, WorkspaceBinding},
};
use configuration_and_feature_flags_contracts::services::settings_events::{
    ChangeOrigin, ChangeTarget, SettingsChange,
};
use configuration_and_feature_flags_contracts::settings::*;
use cordis_plugin_sdk::{PreparedPlugin, Runtime};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tempfile::tempdir;
use tokio::sync::Notify;

fn engine(root: &Path) -> Arc<SettingsEngine> {
    Arc::new(SettingsEngine::new(SettingsPaths {
        user_dir: root.join("user"),
        home_dir: root.to_owned(),
        additional_dir: None,
    }))
}

fn binding(root: &Path, sources: Vec<ConfigSource>) -> WorkspaceBinding {
    WorkspaceBinding {
        root: root.into(),
        directory: root.into(),
        enabled_sources: Some(sources),
        flag_document: None,
    }
}

#[tokio::test]
async fn reopening_after_the_last_user_of_a_source_loads_changes_made_while_closed() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let file = root.join("user/settings.json");
    fs::create_dir(file.parent().unwrap()).unwrap();
    fs::write(&file, r#"{"model":"old"}"#).unwrap();
    let engine = engine(root);
    let input = binding(root, vec![ConfigSource::User]);
    let first = engine.bind_workspace(input.clone()).unwrap();
    let initial = engine
        .read_config(&first, Some(ConfigSource::User))
        .await
        .unwrap();
    engine.close_workspace(&first);
    fs::write(&file, r#"{"model":"new"}"#).unwrap();
    let second = engine.bind_workspace(input).unwrap();
    let actual = engine
        .read_config(&second, Some(ConfigSource::User))
        .await
        .unwrap();
    let (ConfigRead::Layer(initial), ConfigRead::Layer(actual)) = (initial, actual) else {
        panic!()
    };
    assert_ne!(initial.layer.hash, actual.layer.hash);
}

#[test]
fn global_preferences_cannot_alias_a_layer_file() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("user")).unwrap();
    let settings = root.join("user/settings.json");
    fs::write(&settings, "{}").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&settings, root.join(".cac.json")).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_file(&settings, root.join(".cac.json")) {
        if e.raw_os_error() == Some(1314) {
            return;
        } // Windows without symlink privileges
        panic!("{e}");
    }
    let engine = engine(root);
    assert!(matches!(
        engine.bind_workspace(binding(root, vec![ConfigSource::User])),
        Err(SettingsError::InvalidTarget(_))
    ));
}

#[tokio::test]
async fn global_views_follow_user_settings_when_the_workspace_disables_that_layer() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let engine = engine(root);
    engine
        .register_fields(Registration::new("model", [FieldSpec::string("model")]))
        .unwrap();
    let ws = engine.bind_workspace(binding(root, Vec::new())).unwrap();
    assert!(engine.read_global(&ws).await.unwrap().is_empty());
    fs::create_dir(root.join("user")).unwrap();
    fs::write(root.join("user/settings.json"), r#"{"model":"updated"}"#).unwrap();
    engine.refresh_external().await.unwrap();
    assert_eq!(engine.read_global(&ws).await.unwrap()["model"], "updated");
    assert!(matches!(
        engine.read_config(&ws, Some(ConfigSource::User)).await,
        Err(SettingsError::SourceDisabled { .. })
    ));
}

#[tokio::test]
async fn a_failed_initial_creation_still_watches_for_an_external_user_file() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let user = root.join("user");
    // The bootstrap cannot acquire its lock. An external editor can still create the file.
    fs::create_dir_all(user.join("settings.json.lock")).unwrap();
    let settings = user.join("settings.json");
    let engine = engine(root);
    engine
        .register_fields(Registration::new("example", [FieldSpec::string("label")]))
        .unwrap();
    let mut events = engine.subscribe();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let plugin = runtime
        .context()
        .spawn(PreparedPlugin::prepare(SettingsPlugin, engine.clone()).unwrap())
        .await
        .unwrap();
    plugin.ready().await.unwrap();
    assert!(!settings.exists());
    fs::write(&settings, r#"{"label":"created later"}"#).unwrap();
    let event = tokio::time::timeout(Duration::from_secs(12), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.origin, ChangeOrigin::ExternalChange);
    assert_eq!(
        event.target,
        ChangeTarget::SettingsLayer(ConfigSource::User)
    );
    let workspace = engine
        .bind_workspace(binding(root, vec![ConfigSource::User]))
        .unwrap();
    let ConfigRead::Workspace(view) = engine.read_config(&workspace, None).await.unwrap() else {
        panic!()
    };
    assert_eq!(view.effective["label"], "created later");
    engine.close_workspace(&workspace);
    plugin.retire().await.unwrap();
}

struct SlowHook {
    path: PathBuf,
    started: Notify,
    release: Notify,
}

impl ChangeHook for SlowHook {
    fn review(&self, change: SettingsChange) -> ChangeFuture<'_> {
        Box::pin(async move {
            if change.path == self.path {
                self.started.notify_one();
                self.release.notified().await;
            }
            Ok(0)
        })
    }
}

#[tokio::test]
async fn a_pending_hook_does_not_delay_other_workspaces_or_global_polling_without_a_get() {
    let tmp = tempdir().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let engine = engine(&root);
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let plugin = context
        .spawn(PreparedPlugin::prepare(SettingsPlugin, engine.clone()).unwrap())
        .await
        .unwrap();
    let mut paths = Vec::new();
    for name in ["a", "b"] {
        let project = root.join(name);
        fs::create_dir_all(project.join(".cac")).unwrap();
        let file = project.join(".cac/settings.json");
        fs::write(&file, "{}").unwrap();
        let handle = engine
            .bind_workspace(binding(&project, vec![ConfigSource::Project]))
            .unwrap();
        engine.read_config(&handle, None).await.unwrap();
        paths.push(file);
    }
    let hook = Arc::new(SlowHook {
        path: paths[0].clone(),
        started: Notify::new(),
        release: Notify::new(),
    });
    engine.set_change_hook(Some(hook.clone()));
    let mut events = engine.subscribe();
    fs::write(&paths[0], r#"{"counter":1}"#).unwrap();
    tokio::time::timeout(Duration::from_secs(10), hook.started.notified())
        .await
        .unwrap();
    fs::write(&paths[1], r#"{"counter":2}"#).unwrap();
    fs::write(root.join(".cac.json"), r#"{"theme":"dark"}"#).unwrap();
    let mut global = false;
    let mut other_workspace = false;
    tokio::time::timeout(Duration::from_secs(8), async {
        while !(global && other_workspace) {
            let change = events.recv().await.unwrap();
            assert_eq!(change.origin, ChangeOrigin::ExternalChange);
            assert_ne!(
                change.path, paths[0],
                "the slow hook timed out before the other changes were published"
            );
            global |= change.target == ChangeTarget::GlobalStore;
            other_workspace |= change.path == paths[1];
        }
    })
    .await
    .unwrap();
    hook.release.notify_one();
    plugin.dispose().await.unwrap();
}
