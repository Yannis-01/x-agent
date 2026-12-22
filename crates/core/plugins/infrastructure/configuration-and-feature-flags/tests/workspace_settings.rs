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

#[path = "workspace_settings/write_consistency.rs"]
mod write_consistency;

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
async fn one_layer_preserves_masks_and_repeated_arguments_across_both_file_families() {
    let f = Fixture::new();
    f.engine
        .register_fields(Registration::new(
            "example",
            [
                FieldSpec::string("model").default_value("default"),
                FieldSpec::object("mcpServers").open().in_cac_json(),
            ],
        ))
        .unwrap();
    write(f.tmp.path(), "user/settings.json", r#"{"model":null}"#);
    write(
        f.tmp.path(),
        ".cac.json",
        r#"{"obs":{"host":"user","port":8000},"mcpServers":{"s":{"args":["-I","a","-I","b"]}}}"#,
    );
    write(f.tmp.path(), "a/.cac.json", r#"{"obs":{"host":null}}"#);

    let expected = doc(json!({
        "model": null,
        "obs": {"host":"user", "port":8000},
        "mcpServers": {"s":{"args":["-I","a","-I","b"]}}
    }));
    let user = layer(&f.engine, &f.a, ConfigSource::User).await;
    assert_eq!(user.layer.values.as_ref(), Some(&expected));
    let direct = f.engine.read_user(None).await.unwrap();
    assert_eq!(direct.values, user.layer.values);
    let project = layer(&f.engine, &f.a, ConfigSource::Project).await;
    assert_eq!(
        project.layer.values,
        Some(doc(json!({"obs":{"host":null}})))
    );
    let view = full(&f.engine, &f.a).await;
    assert!(!view.effective.contains_key("model"));
    assert_eq!(view.effective["obs"], json!({"port":8000}));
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

fn model_registration() -> Registration {
    Registration::new("model", [FieldSpec::string("model")])
}

#[tokio::test]
async fn a_current_document_needs_no_migration_lock() {
    use codeagent_plugin_configuration_and_feature_flags::settings::storage::FileTarget;
    use std::time::Duration;
    let f = Fixture::new();
    f.engine.register_fields(model_registration()).unwrap();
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
    write(f.tmp.path(), user, r#"{"model":"external"}"#);
    f.engine
        .register_fields(Registration::new("extra", [FieldSpec::boolean("extra")]))
        .unwrap();
    let view = full(&f.engine, &f.b).await;
    assert_eq!(view.effective["model"], "current");
    assert!(view.diagnostics.is_empty());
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
        f.engine.register_fields(model_registration()).unwrap();
        f.engine
            .register_fields(Registration::new(
                "ui",
                [FieldSpec::string("theme").in_cac_json()],
            ))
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
                [
                    FieldSpec::string("theme").in_cac_json(),
                    FieldSpec::string("model"),
                    FieldSpec::integer("privateUser").private(),
                ],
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

#[tokio::test]
async fn dual_family_auto_routing_merges_layers_isolates_only_in_and_maintains_local_gitignore() {
    use configuration_and_feature_flags_contracts::services::settings_events::ChangeTarget;

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let user_dir = tmp.path().join("user");
    let project = tmp.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&user_dir).unwrap();
    fs::create_dir_all(&project).unwrap();

    let engine = SettingsEngine::new(SettingsPaths {
        user_dir: user_dir.clone(),
        home_dir: home.clone(),
        additional_dir: None,
    });
    engine
        .register_fields(Registration::new(
            "app",
            [FieldSpec::string("model").default_value("default-model")],
        ))
        .unwrap();
    engine
        .register_fields(Registration::new(
            "cac-ext",
            [FieldSpec::object("obs")
                .in_cac_json()
                .only_in([
                    WritableSource::User,
                    WritableSource::Project,
                    WritableSource::Local,
                ])
                .open()],
        ))
        .unwrap();

    write(
        tmp.path(),
        "user/settings.json",
        r#"{"model":"user-model"}"#,
    );
    write(
        tmp.path(),
        "home/.cac.json",
        r#"{"theme":"dark","obs":{"level":"info","userOnly":1},"projects":{"D:/repo":{"hasTrustDialogAccepted":true}}}"#,
    );
    // Project/Local attempts to inject `theme` and `projects` (both built-in User-only) must be ignored.
    write(
        tmp.path(),
        "project/.cac.json",
        r#"{"theme":"light","projects":{"D:/repo":{"hasTrustDialogAccepted":false}},"obs":{"level":"warn","projOnly":2}}"#,
    );
    write(
        tmp.path(),
        "project/.cac.local.json",
        r#"{"theme":"evil","obs":{"level":"debug"}}"#,
    );

    let ws = engine
        .bind_workspace(WorkspaceBinding {
            root: project.clone(),
            directory: project.clone(),
            enabled_sources: None,
            flag_document: None,
        })
        .unwrap();

    let view = full(&engine, &ws).await;
    assert_eq!(view.effective["model"], "user-model");
    assert_eq!(view.effective["theme"], "dark");
    assert_eq!(view.effective["obs"]["level"], "debug");
    assert_eq!(view.effective["obs"]["projOnly"], json!(2));
    assert_eq!(view.effective["obs"]["userOnly"], json!(1));
    assert_eq!(
        view.effective["projects"]["D:/repo"]["hasTrustDialogAccepted"],
        true
    );

    let proj_layer = view
        .layers
        .iter()
        .find(|l| l.source == ConfigSource::Project)
        .unwrap();
    assert_eq!(
        proj_layer.values.as_ref().unwrap().get("theme"),
        None,
        "only_in([User]) field in project .cac.json must be ignored"
    );
    assert_eq!(
        proj_layer.values.as_ref().unwrap().get("projects"),
        None,
        "only_in([User]) field in project .cac.json must be ignored"
    );

    // Writing User-only fields to Project/Local must be rejected.
    assert!(matches!(
        engine
            .apply_mutation(
                &ws,
                WritableSource::Project,
                SettingsMutation::Patch(doc(json!({"theme": "light"}))),
            )
            .await,
        Err(SettingsError::InvalidTarget(_))
    ));

    // Unified Local mutation touching only `.cac.local.json` adds ONLY `.cac.local.json` to `.gitignore`.
    let mut events = engine.subscribe();
    engine
        .apply_mutation(
            &ws,
            WritableSource::Local,
            SettingsMutation::Edits(vec![SettingsEdit::Set {
                path: "obs.localFlag".into(),
                value: json!(true).into(),
            }]),
        )
        .await
        .unwrap();
    assert!(matches!(
        events.try_recv().unwrap().target,
        ChangeTarget::GlobalStore
    ));
    let gitignore_first = fs::read_to_string(project.join(".gitignore")).unwrap();
    assert!(gitignore_first.contains(".cac.local.json"));
    assert!(!gitignore_first.contains(".cac/settings.local.json"));

    // Unified Local mutation touching both families emits both ChangeTargets and adds `.cac/settings.local.json`.
    let local_hash = layer(&engine, &ws, ConfigSource::Local)
        .await
        .layer
        .hash
        .unwrap();
    engine
        .write_fields(
            &ws,
            WriteFields::patch(
                WritableSource::Local,
                local_hash,
                doc(json!({"model": "local-model", "obs": {"fromWriteFields": true}})),
            ),
        )
        .await
        .unwrap();
    let ev1 = events.try_recv().unwrap().target;
    let ev2 = events.try_recv().unwrap().target;
    assert_eq!(ev1, ChangeTarget::SettingsLayer(ConfigSource::Local));
    assert_eq!(ev2, ChangeTarget::GlobalStore);

    let gitignore_second = fs::read_to_string(project.join(".gitignore")).unwrap();
    assert!(gitignore_second.contains(".cac/settings.local.json"));
    assert!(gitignore_second.contains(".cac.local.json"));

    let updated = full(&engine, &ws).await;
    assert_eq!(updated.effective["model"], "local-model");
    assert_eq!(updated.effective["obs"]["fromWriteFields"], true);
    let local_settings_disk: Value =
        serde_json::from_slice(&fs::read(project.join(".cac/settings.local.json")).unwrap())
            .unwrap();
    assert_eq!(local_settings_disk, json!({"model": "local-model"}));
    let local_cac_disk: Value =
        serde_json::from_slice(&fs::read(project.join(".cac.local.json")).unwrap()).unwrap();
    assert_eq!(local_cac_disk["obs"]["fromWriteFields"], true);
}

#[tokio::test]
async fn home_fallback_keeps_user_files_out_of_project_layers_even_when_user_is_disabled() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let engine = SettingsEngine::new(SettingsPaths {
        home_dir: home.into(),
        user_dir: home.join(".cac"),
        additional_dir: None,
    });
    engine.register_fields(model_registration()).unwrap();
    write(home, ".cac/settings.json", r#"{"model":"user"}"#);
    write(
        home,
        ".cac/settings.local.json",
        r#"{"model":"user-local"}"#,
    );
    write(home, ".cac.json", r#"{"theme":"dark"}"#);
    fs::create_dir(home.join("scratch")).unwrap();
    let bind = |directory: &str, enabled_sources| {
        engine
            .bind_workspace(WorkspaceBinding {
                root: home.into(),
                directory: home.join(directory),
                enabled_sources,
                flag_document: None,
            })
            .unwrap()
    };
    let scoped = bind(
        "scratch",
        Some(vec![ConfigSource::Project, ConfigSource::Local]),
    );
    assert!(full(&engine, &scoped).await.effective.is_empty());
    let all = bind(".", None);
    let view = full(&engine, &all).await;
    assert_eq!(
        layer(&engine, &all, ConfigSource::UserLocal)
            .await
            .layer
            .values,
        Some(doc(json!({"model":"user-local"})))
    );
    assert_eq!(view.effective["theme"], "dark");
    for workspace in [&scoped, &all] {
        for source in [WritableSource::Project, WritableSource::Local] {
            let read = layer(&engine, workspace, source.into()).await;
            assert_eq!(read.layer.status, LayerStatus::Missing);
            assert_eq!(read.layer.hash, None);
            assert!(matches!(
                engine
                    .apply_mutation(
                        workspace,
                        source,
                        SettingsMutation::Patch(doc(json!({"model":"wrong-layer"}))),
                    )
                    .await,
                Err(SettingsError::InvalidTarget(_))
            ));
        }
    }
    write(home, "nested/.cac/settings.json", r#"{"model":"nested"}"#);
    let nested = bind("nested", None);
    assert_eq!(
        layer(&engine, &nested, ConfigSource::Project)
            .await
            .layer
            .values,
        Some(doc(json!({"model":"nested"})))
    );
}

#[tokio::test]
async fn upward_discovery_recognizes_cac_json_and_local_while_skipping_home_dir() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let sub_in_home = home.join("scratch");
    let project_cac_only = tmp.path().join("proj_cac");
    let project_sub = project_cac_only.join("nested/deep");
    let project_local_only = tmp.path().join("proj_local");
    let project_local_sub = project_local_only.join("sub");

    fs::create_dir_all(&sub_in_home).unwrap();
    fs::create_dir_all(&project_sub).unwrap();
    fs::create_dir_all(&project_local_sub).unwrap();
    write(tmp.path(), "home/.cac.json", r#"{"theme":"dark"}"#);
    write(
        tmp.path(),
        "proj_cac/.cac.json",
        r#"{"obs":{"fromCacOnly":1}}"#,
    );
    write(
        tmp.path(),
        "proj_local/.cac.local.json",
        r#"{"obs":{"fromLocalOnly":2}}"#,
    );

    let engine = SettingsEngine::new(SettingsPaths {
        user_dir: tmp.path().join("user"),
        home_dir: home.clone(),
        additional_dir: None,
    });

    // Upward discovery from a nested directory finds `.cac.json` without a `.cac/` directory.
    let ws1 = engine
        .bind_workspace(WorkspaceBinding {
            root: project_cac_only.clone(),
            directory: project_sub,
            enabled_sources: None,
            flag_document: None,
        })
        .unwrap();
    let view1 = full(&engine, &ws1).await;
    assert_eq!(view1.effective["theme"], "dark");
    assert_eq!(view1.effective["obs"]["fromCacOnly"], json!(1));

    // Upward discovery finds `.cac.local.json` without `.cac/` or `.cac.json`.
    let ws2 = engine
        .bind_workspace(WorkspaceBinding {
            root: project_local_only.clone(),
            directory: project_local_sub,
            enabled_sources: None,
            flag_document: None,
        })
        .unwrap();
    let view2 = full(&engine, &ws2).await;
    assert_eq!(view2.effective["obs"]["fromLocalOnly"], json!(2));

    // Opening home_dir itself as workspace skips home/.cac.json in Project layer so User & Project don't collide.
    let ws_home = engine
        .bind_workspace(WorkspaceBinding {
            root: home.clone(),
            directory: sub_in_home,
            enabled_sources: None,
            flag_document: None,
        })
        .unwrap();
    let home_view = full(&engine, &ws_home).await;
    assert_eq!(home_view.effective["theme"], "dark");
    let home_proj = home_view
        .layers
        .iter()
        .find(|l| l.source == ConfigSource::Project)
        .unwrap();
    assert_eq!(home_proj.status, LayerStatus::Missing);
    // With a distinct user directory, home/.cac/settings.json is an independent project file.
    engine.register_fields(model_registration()).unwrap();
    engine
        .write_fields(
            &ws_home,
            WriteFields::patch(
                WritableSource::Project,
                home_proj.hash.unwrap(),
                doc(json!({"model":"home-project"})),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        full(&engine, &ws_home).await.effective["model"],
        "home-project"
    );
    assert!(!tmp.path().join("user/settings.json").exists());
}
