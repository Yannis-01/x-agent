mod support;
use cordis_plugin_sdk::Runtime;
use hook_management_contracts::*;
use serde_json::json;
use std::sync::{Arc, Mutex, atomic::Ordering};
use support::*;
fn declaration(id: &str, kind: HookSourceKind) -> HookRegistration {
    let mut entry = registration(definition(
        "PreToolUse",
        json!({"id":id,"type":"command","command":"fixture"}),
    ));
    entry.origin.id = id.into();
    entry.origin.kind = kind;
    entry
}
#[tokio::test]
async fn three_scope_layers_are_additive_isolated_and_settings_only_can_be_disabled() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, Arc::new(Host::default()), vec![]).await;
    let global = service
        .0
        .register(
            HookScope::Global,
            vec![declaration("global", HookSourceKind::Builtin)],
        )
        .unwrap();
    let cwd = service
        .0
        .register(
            HookScope::Cwd {
                cwd: a.path().into(),
            },
            vec![declaration("cwd", HookSourceKind::Plugin)],
        )
        .unwrap();
    service
        .0
        .replace_scope(
            HookScope::Session {
                session_id: "one".into(),
            },
            vec![declaration("settings", HookSourceKind::Settings)],
        )
        .unwrap();
    let dynamic = service
        .0
        .register(
            HookScope::Session {
                session_id: "one".into(),
            },
            vec![declaration("sdk", HookSourceKind::Session)],
        )
        .unwrap();
    assert_eq!(service.0.list(a.path(), "one").unwrap().len(), 4);
    assert_eq!(service.0.list(b.path(), "one").unwrap().len(), 3);
    assert_eq!(service.0.list(b.path(), "two").unwrap().len(), 1);
    service.0.set_disabled(true).unwrap();
    let rows = service.0.list(a.path(), "one").unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows.iter().filter(|entry| entry.enabled).count(), 3);
    assert!(
        rows.iter()
            .any(|entry| entry.origin_id == "settings" && !entry.enabled)
    );
    assert_eq!(
        rows.iter()
            .find(|entry| entry.origin_id == "cwd")
            .unwrap()
            .plugin_name
            .as_deref(),
        Some("cwd")
    );
    assert!(
        service
            .0
            .replace_scope(
                HookScope::Session {
                    session_id: "one".into()
                },
                vec![]
            )
            .is_err()
    );
    dynamic.dispose().unwrap();
    cwd.dispose().unwrap();
    global.dispose().unwrap();
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn settings_provider_reads_five_sources_once_and_session_snapshot_is_frozen() {
    struct Provider(Mutex<Vec<HookSettingsSource>>);
    impl HookSettingsProvider for Provider {
        fn get_settings_for_source<'a>(
            &'a self,
            source: HookSettingsSource,
            _: &'a std::path::Path,
        ) -> HookFuture<'a, Option<HookRegistration>> {
            Box::pin(async move {
                self.0.lock().unwrap().push(source);
                let mut entry = declaration(&format!("{source:?}"), HookSourceKind::Settings);
                entry.origin.content_hash = format!("hash-{source:?}");
                Ok(Some(entry))
            })
        }
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, Arc::new(Host::default()), vec![]).await;
    let provider = Arc::new(Provider(Mutex::new(vec![])));
    service
        .0
        .initialize_session(
            "one".into(),
            std::env::current_dir().unwrap(),
            provider.clone(),
        )
        .await
        .unwrap();
    assert_eq!(provider.0.lock().unwrap().len(), 5);
    assert!(
        provider
            .0
            .lock()
            .unwrap()
            .iter()
            .all(|source| !matches!(source, HookSettingsSource::Managed))
    );
    assert_eq!(
        service
            .0
            .list(&std::env::current_dir().unwrap(), "one")
            .unwrap()
            .len(),
        5
    );
    assert!(
        service
            .0
            .replace_scope(
                HookScope::Session {
                    session_id: "one".into()
                },
                vec![]
            )
            .is_err()
    );
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn alias_dedup_does_not_remove_identical_hooks_in_distinct_matcher_blocks() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let source = registration(
        json!({"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"id":"first","type":"command","command":"x"}]},{"matcher":"Bash|Read","hooks":[{"id":"first","type":"command","command":"x"}]}],"BeforeToolUse":[{"matcher":"Bash","hooks":[{"id":"first","type":"command","command":"x"}]}]}}),
    );
    let (fiber, service) = mount(&runtime, host.clone(), vec![source]).await;
    service.0.invoke(request("PreToolUse")).await.unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 2);
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn reports_never_contain_command_input_output_or_absolute_working_directory() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let sink = Arc::new(RecordingSink::default());
    let host = Arc::new(Host {
        raw: HookRawOutput {
            exit_code: 0,
            stdout: json!({"hookSpecificOutput":{"additionalContext":"private-output"}})
                .to_string(),
            stderr: String::new(),
            environment_script: None,
        },
        ..Default::default()
    });
    let (fiber, service) = mount_with_sink(
        &runtime,
        host,
        vec![registration(definition(
            "PreToolUse",
            json!({"type":"command","command":"private-command --token secret"}),
        ))],
        sink.clone(),
    )
    .await;
    let mut req = request("PreToolUse");
    req.input["private"] = json!("private-input");
    service.0.invoke(req).await.unwrap();
    let json = {
        let records = sink.0.lock().unwrap();
        assert_eq!(records.len(), 1);
        serde_json::to_string(&*records).unwrap()
    };
    for forbidden in [
        "private-command",
        "private-input",
        "private-output",
        "--token",
        "cwd",
    ] {
        assert!(!json.contains(forbidden), "{forbidden}");
    }
    // Handler type is legitimately 'command'; check payload keys separately instead.
    fiber.dispose().await.unwrap();
}

#[tokio::test]
async fn identical_matcher_blocks_keep_independent_automatic_ids_and_execution() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = Arc::new(Host::default());
    let block =
        json!({"matcher":"Bash","hooks":[{"type":"command","command":"fixture","once":true}]});
    let source = registration(json!({"hooks":{"PreToolUse":[block.clone(),block]}}));
    let (fiber, service) = mount(&runtime, host.clone(), vec![source]).await;
    let req = request("PreToolUse");
    let rows = service.0.list(&req.cwd, &req.session_id).unwrap();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].id, rows[1].id);
    service.0.invoke(req.clone()).await.unwrap();
    service.0.invoke(req).await.unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 2);
    fiber.dispose().await.unwrap();
}
