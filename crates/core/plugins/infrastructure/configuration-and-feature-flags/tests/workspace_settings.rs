use codeagent_plugin_configuration_and_feature_flags::settings::validate_registered_fields;
use codeagent_plugin_configuration_and_feature_flags::settings::{
    ChangeFuture, ChangeHook, SettingsEngine, SettingsPaths, WorkspaceBinding,
};
use configuration_and_feature_flags_contracts::services::settings_events::{
    ChangeOrigin, SettingsChange,
};
use configuration_and_feature_flags_contracts::settings::*;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tempfile::TempDir;

fn doc(v: Value) -> Document {
    SettingsValue::from(v).as_object().unwrap().clone()
}
fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}
struct Fixture {
    tmp: TempDir,
    engine: SettingsEngine,
    a: WorkspaceHandle,
    b: WorkspaceHandle,
}
impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let engine = SettingsEngine::new(SettingsPaths {
            user_dir: tmp.path().join("user"),
            additional_dir: None,
            home_dir: tmp.path().to_owned(),
        });
        for dir in ["a", "b"] {
            fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        let bind = |dir| {
            engine
                .bind_workspace(WorkspaceBinding {
                    root: tmp.path().join(dir),
                    directory: tmp.path().join(dir),
                    enabled_sources: None,
                    flag_document: None,
                })
                .unwrap()
        };
        let (a, b) = (bind("a"), bind("b"));
        Self { tmp, engine, a, b }
    }
}
async fn layer(e: &SettingsEngine, w: &WorkspaceHandle, s: ConfigSource) -> LayerConfigView {
    let ConfigRead::Layer(r) = e.read_config(w, Some(s)).await.unwrap() else {
        panic!()
    };
    r
}
async fn full(e: &SettingsEngine, w: &WorkspaceHandle) -> WorkspaceConfigView {
    let ConfigRead::Workspace(r) = e.read_config(w, None).await.unwrap() else {
        panic!()
    };
    r
}

#[test]
fn directory_selectors_share_one_handle_per_resolved_project() {
    let f = Fixture::new();
    let root = f.tmp.path().join("a");
    fs::create_dir_all(root.join("src/nested")).unwrap();
    fs::create_dir_all(root.join("other/.cac")).unwrap();
    let bind = |directory: &str| {
        f.engine
            .bind_workspace(WorkspaceBinding {
                root: root.clone(),
                directory: root.join(directory),
                enabled_sources: None,
                flag_document: None,
            })
            .unwrap()
    };
    assert_eq!(bind("src"), f.a);
    assert_eq!(bind("src/nested"), f.a);
    assert_ne!(bind("other"), f.a);
}

#[tokio::test]
async fn shared_user_change_invalidates_both_workspaces_and_simultaneous_readers_merge_a_once() {
    static BUILDS: AtomicUsize = AtomicUsize::new(0);
    let f = Fixture::new();
    f.engine
        .register_fields(
            Registration::new("model", [FieldSpec::string("model")]).with_validator(
                "v1",
                |s, _| {
                    if s.is_none() {
                        BUILDS.fetch_add(1, Ordering::SeqCst);
                    }
                    vec![]
                },
            ),
        )
        .unwrap();
    write(
        f.tmp.path(),
        "user/settings.json",
        r#"{"model":"base","hidden":123}"#,
    );
    write(
        f.tmp.path(),
        "a/.cac/settings.json",
        r#"{"model":"pinned"}"#,
    );
    let (before_a, before_b) = tokio::join!(full(&f.engine, &f.a), full(&f.engine, &f.b));
    assert_eq!(before_a.layers.len(), 7);
    assert_eq!(before_b.effective, doc(json!({"model":"base"})));
    let user = layer(&f.engine, &f.a, ConfigSource::User).await;
    let project = layer(&f.engine, &f.a, ConfigSource::Project).await;
    let token = user.layer.hash.unwrap();
    let mut events = f.engine.subscribe();
    let saved = f
        .engine
        .write_fields(
            &f.a,
            WriteFields::patch(WritableSource::User, token, doc(json!({"model":"updated"}))),
        )
        .await
        .unwrap();
    assert_ne!(token, saved.hash);
    assert_eq!(
        events.recv().await.unwrap().origin,
        ChangeOrigin::InternalWrite
    );
    let previous = BUILDS.load(Ordering::SeqCst);
    let (a1, a2, b) = tokio::join!(
        full(&f.engine, &f.a),
        layer(&f.engine, &f.a, ConfigSource::User),
        full(&f.engine, &f.b)
    );
    assert_eq!(BUILDS.load(Ordering::SeqCst) - previous, 2);
    assert_eq!(a1.effective_hash, before_a.effective_hash);
    assert_eq!(a2.effective_hash, a1.effective_hash);
    assert_eq!(a2.layer.hash, Some(saved.hash));
    assert_eq!(a2.layer.values, Some(doc(json!({"model":"updated"}))));
    assert_eq!(b.effective, doc(json!({"model":"updated"})));
    assert_ne!(b.effective_hash, before_b.effective_hash);
    assert!(
        matches!(f.engine.write_fields(&f.b,WriteFields::patch(WritableSource::User,token,doc(json!({"model":"stale"})))).await,Err(SettingsError::LayerHashConflict{current_hash,..}) if current_hash==saved.hash)
    );
    assert!(
        f.engine
            .write_fields(
                &f.a,
                WriteFields::patch(
                    WritableSource::Project,
                    project.layer.hash.unwrap(),
                    doc(json!({"model":"new-project"}))
                )
            )
            .await
            .unwrap()
            .changed
    );
    assert_eq!(
        fs::read_to_string(f.tmp.path().join("user/settings.json"))
            .unwrap()
            .parse::<Value>()
            .unwrap()["hidden"],
        123
    );
}
struct Veto(Arc<AtomicUsize>);

fn legacy_model_registration() -> Registration {
    Registration::new("model", [FieldSpec::string("model")]).with_compat(ReadCompat {
        rule_id: "move".into(),
        path_pairs: vec![("oldModel".into(), "model".into())],
        convert: |_, pairs| {
            let p = &pairs[0];
            Ok(vec![CompatEdit {
                from: p.old_path.into(),
                to: p.new_path.into(),
                value: p.old_value.unwrap().clone(),
            }])
        },
    })
}

#[tokio::test]
async fn a_current_document_needs_no_migration_lock() {
    use codeagent_plugin_configuration_and_feature_flags::settings::storage::FileTarget;
    use std::time::Duration;
    let f = Fixture::new();
    f.engine
        .register_fields(legacy_model_registration())
        .unwrap();
    let user = "user/settings.json";
    write(f.tmp.path(), user, r#"{"model":"current"}"#);
    write(f.tmp.path(), "a/.cac/settings.json", "{}");
    let project =
        FileTarget::resolve(&f.tmp.path().join("a"), Path::new(".cac/settings.json")).unwrap();
    let outstanding = project
        .lock(WritableSource::Project, Duration::ZERO)
        .unwrap();
    let view = tokio::time::timeout(Duration::from_secs(2), full(&f.engine, &f.a))
        .await
        .expect("a read of a current file must not wait for its writer");
    assert!(!f.tmp.path().join("user/settings.json.lock").exists());
    drop(outstanding);
    assert_eq!(view.effective["model"], "current");
    assert!(view.diagnostics.is_empty());

    // Rebuilding the catalog must still use the accepted content until external review.
    write(f.tmp.path(), user, r#"{"oldModel":"external"}"#);
    f.engine
        .register_fields(Registration::new("extra", [FieldSpec::boolean("extra")]))
        .unwrap();
    let view = full(&f.engine, &f.b).await;
    assert_eq!(view.effective["model"], "current");
    assert!(view.diagnostics.is_empty());
}

#[tokio::test]
async fn first_migration_replans_if_the_file_changes_while_waiting_for_the_lock() {
    use codeagent_plugin_configuration_and_feature_flags::settings::storage::FileTarget;
    use std::time::Duration;
    static PREVIEWED: tokio::sync::Notify = tokio::sync::Notify::const_new();
    let f = Fixture::new();
    let mut registration = legacy_model_registration();
    registration.compat.as_mut().unwrap().convert = |_, pairs| {
        PREVIEWED.notify_one();
        let p = &pairs[0];
        Ok(vec![CompatEdit {
            from: p.old_path.into(),
            to: p.new_path.into(),
            value: p.old_value.unwrap().clone(),
        }])
    };
    f.engine.register_fields(registration).unwrap();
    write(
        f.tmp.path(),
        "user/settings.json",
        r#"{"oldModel":"baseline"}"#,
    );
    let user = FileTarget::resolve(&f.tmp.path().join("user"), Path::new("settings.json")).unwrap();
    let mut lock = user.lock(WritableSource::User, Duration::ZERO).unwrap();
    let engine = f.engine.clone();
    let handle = f.a.clone();
    let reading = tokio::spawn(async move { full(&engine, &handle).await });
    tokio::time::timeout(Duration::from_secs(3), PREVIEWED.notified())
        .await
        .unwrap();
    lock.commit(doc(json!({"oldModel":"updated","unknown":17})))
        .unwrap();
    drop(lock);
    let view = reading.await.unwrap();
    assert_eq!(view.effective, doc(json!({"model":"updated"})));
    assert_eq!(
        user.read().unwrap().unwrap(),
        doc(json!({"model":"updated","unknown":17}))
    );
}

#[tokio::test]
async fn lock_contention_preserves_readable_layers_until_migration_can_retry() {
    use codeagent_plugin_configuration_and_feature_flags::settings::storage::FileTarget;
    let f = Fixture::new();
    let root = f.tmp.path().join("user");
    write(
        f.tmp.path(),
        "user/settings.json",
        r#"{"oldModel":"saved"}"#,
    );
    write(f.tmp.path(), "a/.cac/settings.json", r#"{"feature":true}"#);
    f.engine
        .register_fields(legacy_model_registration())
        .unwrap();
    f.engine
        .register_fields(Registration::new(
            "features",
            [FieldSpec::boolean("feature")],
        ))
        .unwrap();
    let target = FileTarget::resolve(&root, &root.join("settings.json")).unwrap();
    let locked = target
        .lock(WritableSource::User, std::time::Duration::from_secs(1))
        .unwrap();
    let mut changes = f.engine.subscribe();
    let fallback = full(&f.engine, &f.a).await;
    assert_eq!(
        fallback.effective,
        doc(json!({"model":"saved","feature":true}))
    );
    assert!(
        fallback
            .diagnostics
            .iter()
            .any(|d| d.source == Some(ConfigSource::User))
    );
    assert_eq!(
        f.engine.read_global(&f.a).await.unwrap(),
        doc(json!({"model":"saved"}))
    );
    assert!(changes.try_recv().is_err());
    drop(locked);
    let user_hash = fallback
        .layers
        .iter()
        .find(|l| l.source == ConfigSource::User)
        .unwrap()
        .hash
        .unwrap();
    f.engine
        .write_fields(
            &f.a,
            WriteFields::patch(
                WritableSource::User,
                user_hash,
                doc(json!({"feature":false})),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        changes.try_recv().unwrap().origin,
        ChangeOrigin::InternalWrite
    );
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let restored = full(&f.engine, &f.a).await;
    assert_eq!(restored.effective, fallback.effective);
    assert!(restored.diagnostics.is_empty());
    assert_eq!(
        changes.try_recv().unwrap().origin,
        ChangeOrigin::InternalWrite
    );
    let disk: Value = serde_json::from_slice(&fs::read(target.path()).unwrap()).unwrap();
    assert_eq!(disk, json!({"model":"saved","feature":false}));
}

#[cfg(unix)]
#[tokio::test]
async fn local_save_checks_the_physical_file_behind_a_project_symlink() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let root = f.tmp.path().join("a");
    f.engine.close_workspace(&f.a);
    write(&root, "shared/actual.json", "{}");
    fs::create_dir(root.join(".cac")).unwrap();
    symlink(
        "../shared/actual.json",
        root.join(".cac/settings.local.json"),
    )
    .unwrap();
    let workspace = f
        .engine
        .bind_workspace(WorkspaceBinding {
            root: root.clone(),
            directory: root.clone(),
            enabled_sources: None,
            flag_document: None,
        })
        .unwrap();
    f.engine
        .register_fields(Registration::new("example", [FieldSpec::string("name")]))
        .unwrap();
    let hash = layer(&f.engine, &workspace, ConfigSource::Local)
        .await
        .layer
        .hash
        .unwrap();
    let patch = |hash, name: &str| {
        WriteFields::patch(WritableSource::Local, hash, doc(json!({"name":name})))
    };
    let result = f
        .engine
        .write_fields(&workspace, patch(hash, "saved"))
        .await;
    let Err(SettingsError::PostCommit {
        source: WritableSource::Local,
        hash,
        stage,
    }) = result
    else {
        panic!("the public write must report that the saved target is still visible to Git");
    };
    assert_eq!(stage, "gitignore");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(root.join("shared/actual.json")).unwrap())
            .unwrap(),
        json!({"name":"saved"})
    );
    assert!(!root.join("shared/.gitignore").exists());
    write(&root, "shared/.gitignore", "actual.json\n");
    f.engine
        .write_fields(&workspace, patch(hash, "protected"))
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(root.join("shared/.gitignore")).unwrap(),
        "actual.json\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn readable_legacy_file_migrates_after_write_permission_is_restored() {
    use std::os::unix::fs::PermissionsExt;
    // 0460 has a writable group bit, but the owner only has read permission.
    // Privileged test processes can bypass that denial.
    for mode in [0o444, 0o460] {
        let f = Fixture::new();
        f.engine
            .register_fields(legacy_model_registration())
            .unwrap();
        write(
            f.tmp.path(),
            "a/.cac/settings.json",
            r#"{"oldModel":"saved"}"#,
        );
        let path = f.tmp.path().join("a/.cac/settings.json");
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        if mode == 0o460 && fs::OpenOptions::new().write(true).open(&path).is_ok() {
            continue;
        }
        let fallback = full(&f.engine, &f.a).await;
        assert_eq!(fallback.effective["model"], "saved");
        assert!(
            fallback
                .diagnostics
                .iter()
                .any(|d| d.source == Some(ConfigSource::Project))
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            r#"{"oldModel":"saved"}"#
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        assert!(full(&f.engine, &f.a).await.diagnostics.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(),
            json!({"model":"saved"})
        );
    }
}

#[tokio::test]
async fn two_owners_migrate_each_file_once_and_keep_other_fields_and_flag_inputs() {
    static CONVERSIONS: AtomicUsize = AtomicUsize::new(0);
    let f = Fixture::new();
    for (owner, old, new) in [
        ("sandbox", "sandbox.enabled", "sandboxEnabled"),
        ("model", "modelAccess.defaultModel", "model"),
    ] {
        let field = if owner == "model" {
            FieldSpec::string("model")
        } else {
            FieldSpec::object("sandbox")
                .properties([FieldSpec::boolean("enabled").stored_at("sandboxEnabled")])
        };
        f.engine
            .register_fields(Registration::new(owner, [field]).with_compat(ReadCompat {
                rule_id: "upgrade".into(),
                path_pairs: vec![(old.into(), new.into())],
                convert: |_, pairs| {
                    CONVERSIONS.fetch_add(1, Ordering::SeqCst);
                    let pair = &pairs[0];
                    Ok(vec![CompatEdit {
                        from: pair.old_path.into(),
                        to: pair.new_path.into(),
                        value: pair.new_value.or(pair.old_value).unwrap().clone(),
                    }])
                },
            }))
            .unwrap();
    }
    let original = r#"{"sandbox":{"enabled":false,"future":81},"modelAccess":{"defaultModel":"older"},"model":"custom"}"#;
    let files = [
        "user/settings.json",
        "a/.cac/settings.json",
        "a/.cac/settings.local.json",
    ];
    for file in files {
        write(f.tmp.path(), file, original);
    }
    let root = f.tmp.path().join("a");
    let scoped = f
        .engine
        .bind_workspace(WorkspaceBinding {
            root: root.clone(),
            directory: root,
            enabled_sources: None,
            flag_document: Some(serde_json::from_str(original).unwrap()),
        })
        .unwrap();
    let mut events = f.engine.subscribe();
    let view = full(&f.engine, &scoped).await;
    assert_eq!(view.effective["model"], "custom");
    assert_eq!(view.effective["sandbox"]["enabled"], false);
    for file in files {
        let raw: Value =
            serde_json::from_slice(&fs::read(f.tmp.path().join(file)).unwrap()).unwrap();
        assert_eq!(
            raw,
            json!({"sandbox":{"future":81},"sandboxEnabled":false,"model":"custom"})
        );
        assert_eq!(
            events.try_recv().unwrap().origin,
            ChangeOrigin::InternalWrite
        );
    }
    assert!(events.try_recv().is_err());
    assert_eq!(CONVERSIONS.load(Ordering::SeqCst), 8);
    full(&f.engine, &scoped).await;
    full(&f.engine, &f.b).await;
    assert_eq!(CONVERSIONS.load(Ordering::SeqCst), 8);
}
impl ChangeHook for Veto {
    fn review(&self, _: SettingsChange) -> ChangeFuture<'_> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(2) })
    }
}
#[tokio::test]
async fn external_veto_keeps_accepted_state_and_prevents_overwrite_then_next_edit_is_published() {
    let f = Fixture::new();
    f.engine
        .register_fields(Registration::new("model", [FieldSpec::string("model")]))
        .unwrap();
    write(f.tmp.path(), "user/settings.json", r#"{"model":"before"}"#);
    let old = layer(&f.engine, &f.a, ConfigSource::User).await;
    let mut events = f.engine.subscribe();
    let calls = Arc::new(AtomicUsize::new(0));
    f.engine
        .set_change_hook(Some(Arc::new(Veto(calls.clone()))));
    write(f.tmp.path(), "user/settings.json", r#"{"model":"vetoed"}"#);
    f.engine.refresh_external().await.unwrap();
    f.engine.refresh_external().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        old.layer.hash,
        layer(&f.engine, &f.a, ConfigSource::User).await.layer.hash
    );
    assert!(matches!(
        f.engine
            .write_fields(
                &f.a,
                WriteFields::patch(
                    WritableSource::User,
                    old.layer.hash.unwrap(),
                    doc(json!({"model":"lost"}))
                )
            )
            .await,
        Err(SettingsError::LayerHashConflict { .. })
    ));
    assert!(events.try_recv().is_err());
    f.engine.set_change_hook(None);
    write(
        f.tmp.path(),
        "user/settings.json",
        r#"{"model":"accepted"}"#,
    );
    f.engine.refresh_external().await.unwrap();
    assert_eq!(
        events.recv().await.unwrap().origin,
        ChangeOrigin::ExternalChange
    );
    assert_eq!(full(&f.engine, &f.a).await.effective["model"], "accepted");
    f.engine.refresh_external().await.unwrap();
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn damaged_and_disabled_files_and_memory_only_flags_are_isolated_by_binding() {
    let f = Fixture::new();
    f.engine
        .register_fields(Registration::new("model", [FieldSpec::string("model")]))
        .unwrap();
    write(f.tmp.path(), "a/.cac/settings.json", "[");
    let broken = layer(&f.engine, &f.a, ConfigSource::Project).await;
    assert_eq!(broken.layer.status, LayerStatus::Invalid);
    assert!(broken.layer.hash.is_none());
    assert!(!broken.diagnostics.is_empty());
    let root = f.tmp.path().join("a");
    let scoped = f
        .engine
        .bind_workspace(WorkspaceBinding {
            root: root.clone(),
            directory: root,
            enabled_sources: Some(vec![]),
            flag_document: Some(doc(json!({"model":"flag"}))),
        })
        .unwrap();
    let view = full(&f.engine, &scoped).await;
    assert_eq!(view.effective["model"], "flag");
    assert!(view.diagnostics.is_empty());
    assert!(matches!(
        f.engine
            .read_config(&scoped, Some(ConfigSource::Project))
            .await,
        Err(SettingsError::SourceDisabled { .. })
    ));
    assert_eq!(
        fs::read_to_string(f.tmp.path().join("a/.cac/settings.json")).unwrap(),
        "["
    );
    f.engine.close_workspace(&scoped);
    assert!(matches!(
        f.engine.read_config(&scoped, None).await,
        Err(SettingsError::UnknownWorkspace)
    ));
}

#[tokio::test]
async fn owner_controls_write_validation_and_only_managed_children_get_runtime_env() {
    let f = Fixture::new();
    f.engine
        .register_fields(
            Registration::new(
                "owner",
                [
                    FieldSpec::number("temperature").range(0., 2.),
                    FieldSpec::object("env").open(),
                ],
            )
            .with_validator("limits", |s, d| {
                validate_registered_fields(&[FieldSpec::number("temperature").range(0., 2.)], s, d)
            })
            .with_public_projection("env", |d| {
                d.remove("env");
            }),
        )
        .unwrap();
    write(
        f.tmp.path(),
        "user/settings.json",
        r#"{"temperature":1,"env":{"LANG":"C","MY_VARIABLE":"ok","ld_preload":"deny","CODEAGENT3_AUTH_TOKEN":"deny"}}"#,
    );
    let view = full(&f.engine, &f.a).await;
    assert!(!view.effective.contains_key("env"));
    let env = f.engine.runtime_env(&f.a).await.unwrap();
    assert_eq!(
        env.into_iter().collect::<Vec<_>>(),
        vec![
            ("LANG".into(), "C".into()),
            ("MY_VARIABLE".into(), "ok".into())
        ]
    );
    let target = layer(&f.engine, &f.a, ConfigSource::Project).await;
    let change = WriteFields::patch(
        WritableSource::Project,
        target.layer.hash.unwrap(),
        doc(json!({"temperature":8})),
    );
    f.engine.write_fields(&f.a, change).await.unwrap();
    let view = full(&f.engine, &f.a).await;
    assert_eq!(view.effective["temperature"], json!(1));
    assert_eq!(
        view.layers
            .into_iter()
            .find(|l| l.source == ConfigSource::Project)
            .unwrap()
            .values
            .unwrap()["temperature"],
        json!(8)
    );
}

#[tokio::test]
async fn global_update_rejects_an_unreadable_response_source_before_writing_either_file() {
    for (user, global, patch) in [
        (r#"{"oldModel":"one"}"#, "{", json!({"model":"two"})),
        ("{", r#"{"theme":"dark"}"#, json!({"theme":"light"})),
    ] {
        let f = Fixture::new();
        f.engine
            .register_fields(legacy_model_registration())
            .unwrap();
        f.engine
            .register_fields(Registration::new("ui", [FieldSpec::string("theme")]))
            .unwrap();
        write(f.tmp.path(), "user/settings.json", user);
        write(f.tmp.path(), ".cac.json", global);
        f.engine.refresh_external().await.unwrap();
        let mut events = f.engine.subscribe();
        assert!(matches!(
            f.engine.update_global(&f.a, doc(patch)).await,
            Err(SettingsError::SourceSyntax(_))
        ));
        assert_eq!(
            fs::read_to_string(f.tmp.path().join("user/settings.json")).unwrap(),
            user
        );
        assert_eq!(
            fs::read_to_string(f.tmp.path().join(".cac.json")).unwrap(),
            global
        );
        assert!(events.try_recv().is_err());
    }
}

#[tokio::test]
async fn split_global_update_reports_second_file_conflict_and_preserves_private_state() {
    use codeagent_plugin_configuration_and_feature_flags::settings::storage::FileTarget;
    let f = Fixture::new();
    f.engine
        .register_fields(
            Registration::new(
                "ui",
                [FieldSpec::string("theme"), FieldSpec::string("model")],
            )
            .with_validator("ui", |_, _| vec![]),
        )
        .unwrap();
    write(
        f.tmp.path(),
        "user/settings.json",
        r#"{"model":"one","privateUser":22}"#,
    );
    write(
        f.tmp.path(),
        ".cac.json",
        r#"{"theme":"dark","token":"private"}"#,
    );
    let public = f.engine.read_global(&f.a).await.unwrap();
    assert_eq!(public, doc(json!({"model":"one","theme":"dark"})));
    let global = FileTarget::resolve(f.tmp.path(), &f.tmp.path().join(".cac.json")).unwrap();
    let mut held = global
        .lock(WritableSource::User, std::time::Duration::from_secs(1))
        .unwrap();
    let mut events = f.engine.subscribe();
    let e = f.engine.clone();
    let a = f.a.clone();
    let saving = tokio::spawn(async move {
        e.update_global(&a, doc(json!({"model":"two","theme":"light"})))
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    let mut concurrent = held.document().unwrap().clone();
    concurrent.insert("theme".into(), "other".into());
    held.commit(concurrent).unwrap();
    drop(held);
    assert!(
        matches!(saving.await.unwrap(),Err(SettingsError::PartialGlobal{user_status,global_status,..}) if user_status=="committed" && global_status=="not_committed")
    );
    f.engine.refresh_external().await.unwrap();
    assert_eq!(
        f.engine.read_global(&f.a).await.unwrap(),
        doc(json!({"model":"two","theme":"other"}))
    );
    let disk: Value =
        serde_json::from_slice(&fs::read(f.tmp.path().join(".cac.json")).unwrap()).unwrap();
    assert_eq!(disk["token"], "private");
}

#[test]
fn binding_a_missing_directory_is_an_invalid_request() {
    let tmp = TempDir::new().unwrap();
    let engine = SettingsEngine::new(SettingsPaths {
        user_dir: tmp.path().join("user"),
        additional_dir: None,
        home_dir: tmp.path().to_owned(),
    });
    let missing = tmp.path().join("missing");
    let error = engine
        .bind_workspace(WorkspaceBinding {
            root: missing.clone(),
            directory: missing,
            enabled_sources: None,
            flag_document: None,
        })
        .unwrap_err();
    // 目录不存在由调用方的入参造成，不能报告成存储故障。
    assert!(matches!(error, SettingsError::InvalidRequest(_)), "{error}");
}
