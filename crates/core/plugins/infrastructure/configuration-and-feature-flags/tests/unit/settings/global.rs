use super::*;
use crate::settings::{SettingsPaths, WorkspaceBinding};
use std::fs;

#[tokio::test]
async fn accepted_global_update_returns_its_saved_values_after_workspace_close() {
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let user = root.join("user");
    fs::create_dir(&user).unwrap();
    let engine = SettingsEngine::new(SettingsPaths {
        user_dir: user.clone(),
        home_dir: root.to_owned(),
        additional_dir: None,
    });
    let handle = engine
        .bind_workspace(WorkspaceBinding {
            root: root.into(),
            directory: root.into(),
            enabled_sources: Some(vec![ConfigSource::User]),
            flag_document: None,
        })
        .unwrap();
    engine
        .register_fields(Registration::new(
            "example",
            [FieldSpec::string("theme"), FieldSpec::string("displayName")],
        ))
        .unwrap();
    engine.read_global(&handle).await.unwrap();
    let global = engine.global_target().unwrap();
    let gate = engine.gate(global.path()).lock_owned().await;
    let patch = json!({"theme":"dark","displayName":"Ada"})
        .as_object()
        .unwrap()
        .clone();
    let mut update = std::pin::pin!(engine.update_global(&handle, patch.clone()));
    // Poll through admission, and keep the global file unavailable for commit.
    tokio::select! {
        biased;
        done = &mut update => panic!("update finished while its file was locked: {done:?}"),
        () = std::future::ready(()) => {}
    }
    engine.close_workspace(&handle);
    drop(gate);
    assert_eq!(update.await.unwrap(), patch);
    assert!(matches!(
        engine
            .update_global(
                &handle,
                json!({"theme":"light"}).as_object().unwrap().clone()
            )
            .await,
        Err(SettingsError::UnknownWorkspace)
    ));
    for (path, expected) in [
        (global.path().to_owned(), json!({"theme":"dark"})),
        (user.join("settings.json"), json!({"displayName":"Ada"})),
    ] {
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap(),
            expected
        );
    }
}

#[test]
fn a_reserved_global_identity_is_rejected_by_workspace_and_global_user_bindings() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let user = root.join("user");
    fs::create_dir(&user).unwrap();
    let engine = SettingsEngine::new(SettingsPaths {
        user_dir: user.clone(),
        home_dir: root.to_owned(),
        additional_dir: None,
    });
    // Supply the canonical identity an in-home file alias would resolve to.
    // This exercises the conflicting-role checks even on Windows without symlink privileges.
    let target = FileTarget::resolve(&user, &user.join("settings.json")).unwrap();
    engine.inner.global_target.set(target).unwrap();
    assert!(matches!(
        engine.global_user(),
        Err(SettingsError::InvalidTarget(_))
    ));
    assert!(matches!(
        engine.bind_workspace(WorkspaceBinding {
            root: root.to_owned(),
            directory: root.to_owned(),
            enabled_sources: Some(vec![ConfigSource::User]),
            flag_document: None,
        }),
        Err(SettingsError::InvalidTarget(_))
    ));
}

#[tokio::test]
async fn a_rejected_cold_global_patch_never_starts_the_user_migration() {
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CANDIDATE_CHECKS: AtomicUsize = AtomicUsize::new(0);
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let user = root.join("user");
    fs::create_dir(&user).unwrap();
    let settings = user.join("settings.json");
    let legacy = br#"{"oldModel":"before","unknown":19}"#;
    fs::write(&settings, legacy).unwrap();
    let engine = SettingsEngine::new(SettingsPaths {
        user_dir: user.clone(),
        home_dir: root.to_owned(),
        additional_dir: None,
    });
    let workspace = engine
        .bind_workspace(WorkspaceBinding {
            root: root.to_owned(),
            directory: root.to_owned(),
            enabled_sources: Some(vec![ConfigSource::User]),
            flag_document: None,
        })
        .unwrap();
    engine
        .register_fields(
            Registration::new("model", [FieldSpec::string("model")])
                .with_compat(ReadCompat {
                    rule_id: "move".into(),
                    path_pairs: vec![("oldModel".into(), "model".into())],
                    convert: |_, pairs| {
                        Ok(vec![CompatEdit {
                            from: pairs[0].old_path.into(),
                            to: pairs[0].new_path.into(),
                            value: pairs[0].old_value.unwrap().clone(),
                        }])
                    },
                })
                .with_validator("model-check", |source, doc| {
                    if doc.get("model") == Some(&json!("after")) {
                        CANDIDATE_CHECKS.fetch_add(1, Ordering::SeqCst);
                    }
                    validate_registered_fields(&[FieldSpec::string("model")], source, doc)
                }),
        )
        .unwrap();
    engine
        .register_fields(Registration::new("ui", [FieldSpec::string("theme")]))
        .unwrap();
    let mut events = engine.subscribe();
    for patch in [
        json!({"theme":17,"model":"unused"}),
        json!({"model":17,"theme":"dark"}),
    ] {
        assert!(
            engine
                .update_global(&workspace, patch.as_object().unwrap().clone())
                .await
                .is_err()
        );
        assert_eq!(fs::read(&settings).unwrap(), legacy);
        assert!(!user.join("settings.json.lock").exists());
        assert!(!root.join(".cac.json").exists());
        assert!(events.try_recv().is_err());
    }
    let patch = json!({"model":"after","theme":"dark"});
    assert_eq!(
        engine
            .update_global(&workspace, patch.as_object().unwrap().clone())
            .await
            .unwrap(),
        patch.as_object().unwrap().clone()
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(settings).unwrap()).unwrap(),
        json!({"model":"after","unknown":19})
    );
    // Once during mutation validation and once during projection of the successful response.
    assert_eq!(CANDIDATE_CHECKS.load(Ordering::SeqCst), 2);
}
