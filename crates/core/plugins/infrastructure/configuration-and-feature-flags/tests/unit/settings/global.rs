use super::*;
use crate::settings::{SettingsPaths, WorkspaceBinding};
use std::fs;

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
