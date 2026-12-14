use super::*;
use codeagent_plugin_configuration_and_feature_flags::settings::storage::FileTarget;
use std::time::Duration;

fn patch(value: Value) -> SettingsMutation {
    SettingsMutation::Patch(doc(value))
}

#[tokio::test]
async fn blind_edits_cannot_publish_pending_or_vetoed_settings() {
    let f = Fixture::new();
    f.engine
        .register_fields(Registration::new(
            "example",
            [FieldSpec::string("model"), FieldSpec::boolean("enabled")],
        ))
        .unwrap();
    write(
        f.tmp.path(),
        "user/settings.json",
        r#"{"model":"accepted"}"#,
    );
    let accepted = f.engine.read_user(None).await.unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    f.engine
        .set_change_hook(Some(Arc::new(Veto(calls.clone()))));
    let mut events = f.engine.subscribe();

    let external = r#"{"model":"external"}"#;
    write(f.tmp.path(), "user/settings.json", external);
    for reviewed in [false, true] {
        if reviewed {
            f.engine.refresh_external().await.unwrap();
            assert_eq!(calls.load(Ordering::SeqCst), 1);
        }
        let edit = patch(json!({"enabled":true,"theme":"dark"}));
        assert!(matches!(
            f.engine
                .apply_mutation(&f.a, WritableSource::User, edit.clone())
                .await,
            Err(SettingsError::SourceBusy(_))
        ));
        assert!(matches!(
            f.engine.write_user(edit, None).await,
            Err(SettingsError::SourceBusy(_))
        ));
        assert_eq!(
            fs::read_to_string(f.tmp.path().join("user/settings.json")).unwrap(),
            external
        );
        assert!(!f.tmp.path().join(".cac.json").exists());
        assert!(events.try_recv().is_err());
        assert_eq!(f.engine.read_user(None).await.unwrap().hash, accepted.hash);
        assert_eq!(full(&f.engine, &f.a).await.effective["model"], "accepted");
    }

    f.engine.set_change_hook(None);
    write(f.tmp.path(), "user/settings.json", r#"{"model":"next"}"#);
    f.engine.refresh_external().await.unwrap();
    f.engine
        .write_user(patch(json!({"enabled":true})), None)
        .await
        .unwrap();
    assert_eq!(
        full(&f.engine, &f.a).await.effective,
        doc(json!({"model":"next","enabled":true}))
    );
}

#[tokio::test]
async fn removing_a_missing_cac_key_preserves_the_reusable_layer_hash() {
    let f = Fixture::new();
    write(f.tmp.path(), "user/settings.json", "{}");
    let before = f.engine.read_user(None).await.unwrap().hash.unwrap();
    let mut events = f.engine.subscribe();
    let first = f
        .engine
        .write_user(
            SettingsMutation::Edits(vec![SettingsEdit::Remove {
                path: "theme".into(),
            }]),
            Some(before),
        )
        .await
        .unwrap();
    assert!(!first.changed);
    assert_eq!(first.hash, before);
    assert!(!f.tmp.path().join(".cac.json").exists());
    assert!(events.try_recv().is_err());

    let created = f
        .engine
        .write_user(patch(json!({"theme":"light"})), Some(first.hash))
        .await
        .unwrap();
    let emptied = f
        .engine
        .write_user(patch(json!({"theme":null})), Some(created.hash))
        .await
        .unwrap();
    assert!(emptied.changed);
    assert_ne!(
        emptied.hash, before,
        "an existing empty file is distinct from absence"
    );
    assert_eq!(
        f.engine.read_user(None).await.unwrap().hash,
        Some(emptied.hash)
    );
}

#[tokio::test]
async fn a_split_write_retains_the_first_lock_until_the_layer_hash_is_final() {
    let f = Fixture::new();
    f.engine.register_fields(model_registration()).unwrap();
    let root = f.tmp.path();
    write(root, "user/settings.json", r#"{"model":"before"}"#);
    let initial = f.engine.read_user(None).await.unwrap().hash.unwrap();
    let settings = FileTarget::resolve(root, &root.join("user/settings.json")).unwrap();
    let global = FileTarget::resolve(root, &root.join(".cac.json")).unwrap();
    let held = global.lock(WritableSource::User, Duration::ZERO).unwrap();
    let mut events = f.engine.subscribe();
    let engine = f.engine.clone();
    let saving = tokio::spawn(async move {
        engine
            .write_user(
                patch(json!({"model":"after","theme":"light"})),
                Some(initial),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    let intermediate = f.engine.read_user(None).await.unwrap().hash.unwrap();
    assert_ne!(intermediate, initial);
    // A separate process must not be able to change the first document while
    // the writer is waiting for the second lock.
    assert!(matches!(
        settings.lock(WritableSource::User, Duration::from_millis(100)),
        Err(SettingsError::LockTimeout { .. })
    ));
    drop(held);
    let result = saving.await.unwrap().unwrap();
    assert_eq!(
        f.engine.read_user(None).await.unwrap().hash,
        Some(result.hash)
    );
    assert!(matches!(
        f.engine.write_user(patch(json!({"model":"racing"})), Some(intermediate)).await,
        Err(SettingsError::LayerHashConflict { current_hash, .. }) if current_hash == result.hash
    ));
}

#[tokio::test]
async fn local_partial_commit_protects_the_saved_file_and_reports_the_remaining_work() {
    let f = Fixture::new();
    f.engine.register_fields(model_registration()).unwrap();
    let root = f.tmp.path().join("a");
    // A directory cannot serve as the sidecar lock for the second file.
    fs::create_dir(root.join(".cac.local.json.lock")).unwrap();
    let edit = patch(json!({"model":"local","obs":{"host":"test"}}));
    let failed = f
        .engine
        .apply_mutation(&f.a, WritableSource::Local, edit.clone())
        .await;
    assert!(
        matches!(failed, Err(SettingsError::PartialGlobal { user_status, global_status, .. })
        if user_status == "committed" && global_status == "not_committed")
    );
    assert!(root.join(".cac/settings.local.json").is_file());
    assert!(!root.join(".cac.local.json").exists());
    let rules = fs::read_to_string(root.join(".gitignore")).unwrap();
    assert!(rules.contains(".cac/settings.local.json"));
    assert!(!rules.contains(".cac.local.json"));

    fs::remove_dir(root.join(".cac.local.json.lock")).unwrap();
    let result = f
        .engine
        .apply_mutation(&f.a, WritableSource::Local, edit)
        .await
        .unwrap();
    assert_eq!(
        layer(&f.engine, &f.a, ConfigSource::Local).await.layer.hash,
        Some(result.hash)
    );
    let rules = fs::read_to_string(root.join(".gitignore")).unwrap();
    for path in [".cac/settings.local.json", ".cac.local.json"] {
        assert_eq!(rules.matches(path).count(), 1);
    }
}

#[tokio::test]
async fn a_cac_only_edit_compares_the_layer_after_waiting_for_another_settings_writer() {
    let f = Fixture::new();
    f.engine.register_fields(model_registration()).unwrap();
    let root = f.tmp.path();
    write(root, "user/settings.json", r#"{"model":"one"}"#);
    let initial = f.engine.read_user(None).await.unwrap().hash.unwrap();

    // An independent writer already owns the settings sidecar. A cac-only write
    // cannot use the old layer token while that writer is preparing a new version.
    let target = FileTarget::resolve(root, &root.join("user/settings.json")).unwrap();
    let mut other = target.lock(WritableSource::User, Duration::ZERO).unwrap();
    let mut save = std::pin::pin!(
        f.engine
            .write_user(patch(json!({"theme":"dark"})), Some(initial))
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut save)
            .await
            .is_err()
    );
    let current = other.commit(doc(json!({"model":"two"}))).unwrap();
    drop(other);
    assert!(matches!(
        save.await, Err(SettingsError::LayerHashConflict { current_hash, .. }) if current_hash == current.hash
    ));
    assert!(!root.join(".cac.json").exists());
}

#[tokio::test]
async fn a_damaged_companion_cannot_yield_a_fabricated_layer_hash() {
    for (settings, cac, mutation) in [
        ("{", "{}", json!({"theme":"light"})),
        ("{}", "{", json!({"model":"new"})),
    ] {
        let f = Fixture::new();
        f.engine.register_fields(model_registration()).unwrap();
        let root = f.tmp.path();
        write(root, "user/settings.json", settings);
        write(root, ".cac.json", cac);
        assert!(matches!(
            f.engine.write_user(patch(mutation), None).await,
            Err(SettingsError::SourceSyntax(_))
        ));
        assert_eq!(
            fs::read_to_string(root.join("user/settings.json")).unwrap(),
            settings
        );
        assert_eq!(fs::read_to_string(root.join(".cac.json")).unwrap(), cac);
    }
}

#[tokio::test]
async fn blind_writes_publish_an_external_cac_change_even_when_the_edit_is_a_noop() {
    for (edit, changed) in [
        (json!({"model": "new"}), true),
        (json!({"theme": "light"}), false),
        (json!({}), false),
    ] {
        let f = Fixture::new();
        f.engine.register_fields(model_registration()).unwrap();
        write(f.tmp.path(), ".cac.json", r#"{"theme":"dark"}"#);
        let before = f.engine.read_user(None).await.unwrap().hash.unwrap();
        let mut events = f.engine.subscribe();
        write(f.tmp.path(), ".cac.json", r#"{"theme":"light"}"#);
        let saved = f.engine.write_user(patch(edit), None).await.unwrap();
        assert_eq!(saved.changed, changed);
        assert_ne!(saved.hash, before);
        let immediate = f.engine.read_user(None).await.unwrap();
        assert_eq!(immediate.hash, Some(saved.hash));
        assert_eq!(immediate.values.unwrap()["theme"], "light");
        assert_eq!(
            events.try_recv().unwrap().origin,
            ChangeOrigin::ExternalChange
        );
        if changed {
            assert_eq!(
                events.try_recv().unwrap().origin,
                ChangeOrigin::InternalWrite
            );
        }
        f.engine.refresh_external().await.unwrap();
        assert!(events.try_recv().is_err());
        f.engine
            .write_user(patch(json!({"theme":"blue"})), Some(saved.hash))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn removing_missing_settings_does_not_create_a_nested_project_boundary() {
    let f = Fixture::new();
    f.engine.register_fields(model_registration()).unwrap();
    let root = f.tmp.path().join("a");
    let child = root.join("child");
    fs::create_dir(&child).unwrap();
    write(&root, ".cac/settings.json", r#"{"model":"parent"}"#);
    let bind = |base: &Path| {
        f.engine
            .bind_workspace(WorkspaceBinding {
                root: base.into(),
                directory: child.clone(),
                enabled_sources: None,
                flag_document: None,
            })
            .unwrap()
    };
    let nested = bind(&child);
    for key in ["obs.host", "model"] {
        let saved = f
            .engine
            .apply_mutation(
                &nested,
                WritableSource::Local,
                SettingsMutation::Edits(vec![SettingsEdit::Remove { path: key.into() }]),
            )
            .await
            .unwrap();
        assert!(!saved.changed);
        assert!(!child.join(".cac").exists());
        assert!(!child.join(".cac.local.json").exists());
        assert_eq!(
            full(&f.engine, &bind(&root)).await.effective["model"],
            "parent"
        );
    }
}
