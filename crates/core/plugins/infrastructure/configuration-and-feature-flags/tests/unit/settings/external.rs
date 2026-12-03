use super::*;
use crate::settings::{SettingsPaths, WorkspaceBinding};
use configuration_and_feature_flags_contracts::settings::ConfigSource;
use std::fs;
use tokio::sync::Notify;

struct PausedReview {
    started: Notify,
    resume: Notify,
}

impl ChangeHook for PausedReview {
    fn review(&self, _: SettingsChange) -> ChangeFuture<'_> {
        Box::pin(async {
            self.started.notify_one();
            self.resume.notified().await;
            Ok(0)
        })
    }
}

#[tokio::test]
async fn review_publishes_only_while_its_source_is_still_in_use() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let user_dir = root.join("user");
    fs::create_dir(&user_dir).unwrap();
    let path = user_dir.join("settings.json");
    fs::write(&path, "{}").unwrap();
    let engine = SettingsEngine::new(SettingsPaths {
        user_dir,
        home_dir: root.into(),
        additional_dir: None,
    });
    let binding = WorkspaceBinding {
        root: root.into(),
        directory: root.into(),
        enabled_sources: Some(vec![ConfigSource::User]),
        flag_document: None,
    };
    let a = engine.bind_workspace(binding.clone()).unwrap();
    let other = root.join("project-b");
    fs::create_dir(&other).unwrap();
    let b = engine
        .bind_workspace(WorkspaceBinding {
            root: other.clone(),
            directory: other,
            ..binding
        })
        .unwrap();
    engine.read_config(&a, None).await.unwrap();
    let file = engine
        .workspace_files()
        .into_iter()
        .find(|f| f.source == ConfigSource::User)
        .unwrap();
    let hook = Arc::new(PausedReview {
        started: Notify::new(),
        resume: Notify::new(),
    });
    engine.set_change_hook(Some(hook.clone()));
    let mut events = engine.subscribe();
    for (handle, text, still_open) in [(a, r#"{"n":1}"#, true), (b, r#"{"n":2}"#, false)] {
        fs::write(&path, text).unwrap();
        let mut review = std::pin::pin!(engine.inspect(file.clone(), true));
        tokio::select! {
            done = &mut review => panic!("hook was not called: {done:?}"),
            () = hook.started.notified() => {}
        }
        engine.close_workspace(&handle);
        hook.resume.notify_one();
        review.await.unwrap();
        if still_open {
            assert_eq!(
                events.try_recv().unwrap().origin,
                ChangeOrigin::ExternalChange
            );
        }
    }
    assert!(events.try_recv().is_err());
    {
        let state = engine.state();
        assert!(!state.records.contains_key(file.target.path()));
        assert!(!state.observed.contains_key(file.target.path()));
        assert!(!state.prepared.keys().any(|(p, _)| p == file.target.path()));
    }
    // Periodic reconciliation drops the gate kept alive during the last close.
    engine.watch_batch(true);
    assert!(!engine.state().slots.contains_key(file.target.path()));
}
