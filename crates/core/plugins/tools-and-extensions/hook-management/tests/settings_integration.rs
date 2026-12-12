mod support;
use codeagent_plugin_configuration_and_feature_flags::{
    SettingsPlugin,
    settings::{SettingsEngine, SettingsPaths},
};
use configuration_and_feature_flags_contracts::{
    services::SettingsProvider,
    services::settings_events::{ChangeOrigin, ChangeTarget, ConfigChanged, SettingsChange},
    settings::{ConfigRead, ConfigSource, Document, WorkspaceBinding},
};
use context_management_contracts::session::{
    service::{SessionClosedEvent, SessionCreatedEvent},
    session::{SessionClosedPayload, SessionCreatedPayload},
};
use cordis_plugin_sdk::{FiberHandle, Runtime};
use hook_management_contracts::services::SessionReload;
use hook_management_contracts::*;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
};
use support::*;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    user: PathBuf,
    runtime: Runtime,
    settings: FiberHandle,
}
fn hooks(id: &str) -> Value {
    definition(
        "PreToolUse",
        json!({"id":id,"type":"callback","callback":{"mode":"Full","callbackId":id}}),
    )
}
impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(root.join(".cac")).unwrap();
        let user = temp.path().join("user");
        let additional = temp.path().join("additional");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&additional).unwrap();
        for (file, id) in [
            (user.join("settings.json"), "user"),
            (additional.join("settings.json"), "additional"),
            (root.join(".cac/settings.json"), "project"),
            (root.join(".cac/settings.local.json"), "local"),
        ] {
            std::fs::write(file, hooks(id).to_string()).unwrap();
        }
        let paths = SettingsPaths {
            home_dir: temp.path().into(),
            user_dir: user.clone(),
            additional_dir: Some(additional),
        };
        let runtime = Runtime::new(tokio::runtime::Handle::current());
        let settings = runtime
            .context()
            .plugin(SettingsPlugin, Some(paths))
            .await
            .unwrap();
        Self {
            _temp: temp,
            root,
            user,
            runtime,
            settings,
        }
    }
    fn binding(&self, flag: Value) -> WorkspaceBinding {
        WorkspaceBinding {
            root: self.root.clone(),
            directory: self.root.clone(),
            enabled_sources: Some(vec![
                ConfigSource::User,
                ConfigSource::Additional,
                ConfigSource::Project,
                ConfigSource::Local,
            ]),
            flag_document: Some(serde_json::from_value::<Document>(flag).unwrap()),
        }
    }
    fn req(&self, session: &str) -> ExecuteCodeAgentHookRequest {
        let mut req = request("PreToolUse");
        req.cwd = self.root.clone();
        req.session_id = session.into();
        req
    }
}
#[tokio::test]
async fn real_settings_service_loads_five_sources_and_freezes_existing_sessions() {
    let fixture = Fixture::new().await;
    let host = Arc::new(Host::default());
    let (fiber, service) = mount(&fixture.runtime, host.clone(), vec![]).await;
    let mut early = registration(hooks("runtime"));
    early.origin.kind = HookSourceKind::Session;
    let disposer = service
        .0
        .register(
            HookScope::Session {
                session_id: "old".into(),
            },
            vec![early],
        )
        .unwrap();
    let mut flag = hooks("flag");
    flag["hook"] = json!({"sessionFrozenSnapshot":true});
    service
        .0
        .initialize_workspace_session("old".into(), fixture.binding(flag.clone()))
        .await
        .unwrap();
    let rows = service.0.list(&fixture.root, "old").unwrap();
    assert_eq!(rows.len(), 6);
    let batch = service.0.invoke(fixture.req("old")).await.unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 6);
    assert!(
        batch
            .provenance
            .iter()
            .filter(|origin| origin.kind == HookSourceKind::Settings)
            .all(|origin| origin.content_hash.len() == 64)
    );
    std::fs::write(
        fixture.user.join("settings.json"),
        hooks("new-user").to_string(),
    )
    .unwrap();
    wait_for_settings_hook(&service, &fixture.root, "new-user").await;
    service
        .0
        .initialize_workspace_session("new".into(), fixture.binding(flag))
        .await
        .unwrap();
    assert!(
        service
            .0
            .list(&fixture.root, "old")
            .unwrap()
            .iter()
            .any(|entry| entry.id == "user")
    );
    let new = service.0.list(&fixture.root, "new").unwrap();
    assert_eq!(new.len(), 5);
    assert!(new.iter().any(|entry| entry.id == "new-user"));
    fixture
        .runtime
        .context()
        .emit::<SessionReload>("old".into())
        .unwrap();
    let reloaded = service.0.list(&fixture.root, "old").unwrap();
    assert!(reloaded.iter().any(|entry| entry.id == "new-user"));
    assert!(reloaded.iter().any(|entry| entry.id == "runtime"));
    disposer.dispose().unwrap();
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}

#[tokio::test]
async fn http_listing_prepares_cwd_settings_without_a_session() {
    let fixture = Fixture::new().await;
    let (fiber, service) = mount(&fixture.runtime, Arc::new(Host::default()), vec![]).await;
    service.0.prepare_settings(&fixture.root, "").await.unwrap();
    let rows = service.0.list(&fixture.root, "").unwrap();
    assert!(
        rows.iter().any(|entry| entry.event == "PreToolUse"),
        "settings hooks must be listed after preparing the cwd"
    );
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}

#[tokio::test]
async fn lifecycle_selects_settings_by_session_or_cwd_and_closes_only_the_session() {
    let fixture = Fixture::new().await;
    let (fiber, service) = mount(&fixture.runtime, Arc::new(Host::default()), vec![]).await;
    let ctx = fixture.runtime.context();
    ctx.notify_serial::<SessionCreatedEvent>(
        cordis_plugin_sdk::EventRouting::GlobalOnly,
        SessionCreatedPayload {
            session_id: "live".into(),
            cwd: fixture.root.clone(),
            params: Default::default(),
        },
    )
    .await
    .unwrap();
    let ids = |session| {
        service
            .0
            .list(&fixture.root, session)
            .unwrap()
            .into_iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>()
    };
    assert!(ids("live").iter().any(|id| id == "user"));
    assert_eq!(ids("live"), ids(""));
    assert!(ids("unknown").is_empty());
    let without_session = service.0.invoke(fixture.req("")).await.unwrap();
    assert_eq!(without_session.results.len(), ids("").len());
    let mut wrong_cwd = fixture.req("live");
    wrong_cwd.cwd = fixture.root.join(".cac");
    assert!(
        service
            .0
            .invoke(wrong_cwd)
            .await
            .unwrap()
            .results
            .is_empty()
    );
    std::fs::write(
        fixture.user.join("settings.json"),
        hooks("updated").to_string(),
    )
    .unwrap();
    wait_for_settings_hook(&service, &fixture.root, "updated").await;
    assert_eq!(ids("live"), ids(""));
    ctx.emit::<SessionClosedEvent>(SessionClosedPayload {
        session_id: "live".into(),
        cwd: None,
        reason: Default::default(),
    })
    .unwrap();
    assert!(ids("live").is_empty());
    assert!(ids("").iter().any(|id| id == "updated"));
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}

async fn wait_for_settings_hook(
    service: &hook_management_contracts::services::CodeAgentHooksService,
    cwd: &std::path::Path,
    expected: &str,
) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if service
                .0
                .list(cwd, "")
                .unwrap()
                .iter()
                .any(|entry| entry.id == expected)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the configuration watcher should refresh the public CWD snapshot");
}
#[tokio::test]
async fn disabled_settings_do_not_disable_runtime_registrations() {
    let fixture = Fixture::new().await;
    let host = Arc::new(Host::default());
    let (fiber, service) = mount(&fixture.runtime, host.clone(), vec![]).await;
    let mut builtin = registration(hooks("builtin"));
    builtin.origin.kind = HookSourceKind::Builtin;
    let disposer = service
        .0
        .register(HookScope::Global, vec![builtin])
        .unwrap();
    let mut flag = hooks("flag");
    flag["disableAllHooks"] = true.into();
    service
        .0
        .initialize_workspace_session("session".into(), fixture.binding(flag))
        .await
        .unwrap();
    assert!(service.0.hooks_disabled(&fixture.root, "session").unwrap());
    let rows = service.0.list(&fixture.root, "session").unwrap();
    assert_eq!(rows.len(), 6);
    assert_eq!(rows.iter().filter(|entry| entry.enabled).count(), 1);
    service.0.invoke(fixture.req("session")).await.unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    disposer.dispose().unwrap();
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}
#[tokio::test]
async fn settings_initialization_reports_a_missing_configuration_service() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let (fiber, service) = mount(&runtime, Arc::new(Host::default()), vec![]).await;
    let cwd = std::env::current_dir().unwrap();
    assert!(matches!(
        service
            .0
            .initialize_workspace_session(
                "session".into(),
                WorkspaceBinding {
                    root: cwd.clone(),
                    directory: cwd,
                    enabled_sources: None,
                    flag_document: None
                }
            )
            .await,
        Err(HookError::Unavailable(_))
    ));
    fiber.dispose().await.unwrap();
}
#[tokio::test]
async fn configuration_field_declarations_are_published_by_the_hooks_plugin() {
    let fixture = Fixture::new().await;
    let (fiber, _) = mount(&fixture.runtime, Arc::new(Host::default()), vec![]).await;
    let provider = fixture
        .runtime
        .context()
        .service_snapshot::<SettingsProvider>()
        .unwrap();
    let workspace = provider
        .bind_workspace(fixture.binding(hooks("flag")))
        .await
        .unwrap();
    let configuration_and_feature_flags_contracts::settings::ConfigRead::Workspace(view) =
        provider.read_config(&workspace, None).await.unwrap()
    else {
        panic!()
    };
    assert!(view.effective.contains_key("hooks"));
    assert_eq!(view.effective["disableAllHooks"], false);
    drop(workspace);
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}

#[tokio::test]
async fn invalid_settings_candidate_keeps_runtime_hooks_and_can_be_retried() {
    let fixture = Fixture::new().await;
    let (fiber, service) = mount(&fixture.runtime, Arc::new(Host::default()), vec![]).await;
    let mut early = registration(hooks("runtime"));
    early.origin.kind = HookSourceKind::Session;
    let disposer = service
        .0
        .register(
            HookScope::Session {
                session_id: "session".into(),
            },
            vec![early],
        )
        .unwrap();
    let invalid = json!({"hooks":{"TypoEvent":[{"hooks":[{"type":"command","command":"never"}]}]}});
    assert!(matches!(
        service
            .0
            .initialize_workspace_session("session".into(), fixture.binding(invalid))
            .await,
        Err(HookError::Invalid(_))
    ));
    let rows = service.0.list(&fixture.root, "session").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "runtime");
    service
        .0
        .initialize_workspace_session("session".into(), fixture.binding(hooks("flag")))
        .await
        .unwrap();
    assert_eq!(service.0.list(&fixture.root, "session").unwrap().len(), 6);
    service.0.end_session("session").unwrap();
    assert!(service.0.list(&fixture.root, "session").unwrap().is_empty());
    disposer.dispose().unwrap();
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}
#[tokio::test]
async fn configuration_service_rejects_a_directory_outside_the_trusted_workspace() {
    let fixture = Fixture::new().await;
    let (fiber, service) = mount(&fixture.runtime, Arc::new(Host::default()), vec![]).await;
    let mut binding = fixture.binding(json!({}));
    binding.directory = fixture.user.clone();
    assert!(matches!(
        service
            .0
            .initialize_workspace_session("session".into(), binding)
            .await,
        Err(HookError::Invalid(_))
    ));
    assert!(service.0.list(&fixture.root, "session").unwrap().is_empty());
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}

#[tokio::test]
async fn a_session_that_changed_directory_reads_the_new_directory_settings() {
    let fixture = Fixture::new().await;
    let host = Arc::new(Host::default());
    let (fiber, service) = mount(&fixture.runtime, host.clone(), vec![]).await;
    let ctx = fixture.runtime.context();
    ctx.notify_serial::<SessionCreatedEvent>(
        cordis_plugin_sdk::EventRouting::GlobalOnly,
        SessionCreatedPayload {
            session_id: "live".into(),
            cwd: fixture.root.clone(),
            params: Default::default(),
        },
    )
    .await
    .unwrap();
    let nested = fixture.root.join("nested");
    std::fs::create_dir_all(nested.join(".cac")).unwrap();
    std::fs::write(
        nested.join(".cac/settings.json"),
        hooks("nested").to_string(),
    )
    .unwrap();
    let mut changed = request("CwdChanged");
    changed.cwd = nested.clone();
    changed.session_id = "live".into();
    ctx.waterfall::<hook_management_contracts::services::CwdChangedHook, _, _>(
        changed,
        |_| async { Ok(HookBatchResult::default()) },
    )
    .await
    .unwrap();
    assert!(
        service
            .0
            .list(&nested, "live")
            .unwrap()
            .iter()
            .any(|entry| entry.id == "nested"),
        "CwdChanged should bind settings before returning",
    );
    let mut req = fixture.req("live");
    req.cwd = nested;
    assert!(!service.0.invoke(req).await.unwrap().results.is_empty());
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}

#[tokio::test]
async fn a_project_settings_change_binds_its_root_before_first_use() {
    let fixture = Fixture::new().await;
    let (fiber, service) = mount(&fixture.runtime, Arc::new(Host::default()), vec![]).await;
    assert!(service.0.list(&fixture.root, "").unwrap().is_empty());
    fixture
        .runtime
        .context()
        .notify_serial::<ConfigChanged>(
            cordis_plugin_sdk::EventRouting::GlobalOnly,
            SettingsChange {
                target: ChangeTarget::SettingsLayer(ConfigSource::Project),
                path: fixture.root.join(".cac/settings.json"),
                project_root: Some(fixture.root.clone()),
                origin: ChangeOrigin::ExternalChange,
            },
        )
        .await
        .unwrap();
    assert!(
        service
            .0
            .list(&fixture.root, "")
            .unwrap()
            .iter()
            .any(|entry| entry.id == "project")
    );
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}

fn project_change_hook() -> Value {
    let mut settings = definition(
        "ConfigChange",
        json!({"id":"config","type":"callback","callback":{"mode":"Full","callbackId":"config"}}),
    );
    settings["hooks"]["ConfigChange"][0]["matcher"] = json!("project_settings");
    settings
}

#[tokio::test]
async fn external_change_runs_the_accepted_policy_once_before_refreshing_hooks() {
    for veto in [true, false] {
        let mut fixture = Fixture::new().await;
        // Review uses the canonical event root, including the Windows verbatim prefix.
        fixture.root = fixture.root.canonicalize().unwrap();
        let file = fixture.root.join(".cac/settings.json");
        std::fs::write(&file, project_change_hook().to_string()).unwrap();
        let host = Arc::new(Host {
            raw: HookRawOutput {
                stdout: if veto {
                    json!({"decision":"block"}).to_string()
                } else {
                    "{}".into()
                },
                ..Host::default().raw
            },
            ..Host::default()
        });
        let (fiber, service) = mount(&fixture.runtime, host.clone(), vec![]).await;
        assert!(service.0.event_catalog().iter().any(|metadata| {
            metadata.event == "ConfigChange" && metadata.trigger_available && metadata.can_block
        }));
        let engine = fixture
            .settings
            .effective_config()
            .unwrap()
            .get::<Arc<SettingsEngine>>()
            .unwrap();
        let binding = fixture.binding(json!({}));
        let workspace = engine.bind_workspace(binding.clone()).unwrap();
        let generation = service
            .0
            .initialize_workspace_session("session".into(), binding)
            .await
            .unwrap();
        let mut changes = engine.subscribe();
        // The candidate removes the very policy that must review it.
        std::fs::write(&file, hooks("replacement").to_string()).unwrap();
        engine.refresh_external().await.unwrap();
        let ConfigRead::Layer(view) = engine
            .read_config(&workspace, Some(ConfigSource::Project))
            .await
            .unwrap()
        else {
            panic!()
        };
        let values = view.layer.values.unwrap();
        assert_eq!(values["hooks"].get("ConfigChange").is_some(), veto);
        if veto {
            assert!(changes.try_recv().is_err());
        } else {
            let event = changes.try_recv().unwrap();
            assert_eq!(event.origin, ChangeOrigin::ExternalChange);
            wait_for_settings_hook(&service, &fixture.root, "replacement").await;
        }
        let inputs = host.inputs.lock().unwrap().clone();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0]["source"], json!("project_settings"));
        assert_eq!(
            inputs[0]["cwd"],
            json!(fixture.root.canonicalize().unwrap())
        );
        assert_eq!(inputs[0]["file_path"], json!(file.canonicalize().unwrap()));
        let recheck = service
            .0
            .evaluate_decision(DecisionRecheck {
                guard_id: "user".into(),
                generation,
                request: fixture.req("session"),
            })
            .await;
        if veto {
            let batch = recheck.expect("a veto must preserve the accepted generation");
            assert_eq!(batch.generation, generation);
            assert_eq!(batch.results.len(), 1);
            assert_eq!(batch.results[0].hook_id, "user");
        } else {
            assert!(matches!(recheck, Err(HookError::Retired)));
        }
        engine.close_workspace(&workspace);
        fiber.dispose().await.unwrap();
        fixture.settings.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn external_review_returns_a_veto_before_a_slow_peer_finishes_reporting() {
    use codeagent_plugin_hook_management::callback::CallbackHookHost;
    use std::time::Duration;
    use tokio::sync::Notify;

    let fixture = Fixture::new().await;
    let file = fixture.root.join(".cac/settings.json");
    let mut policy = project_change_hook();
    policy["hooks"]["ConfigChange"][0]["hooks"]
        .as_array_mut()
        .unwrap()
        .push(
            json!({"id":"slow","type":"callback","callback":{"mode":"Full","callbackId":"slow"}}),
        );
    std::fs::write(&file, policy.to_string()).unwrap();

    let host = Arc::new(CallbackHookHost::new(Arc::new(Host::default())));
    host.register_callback(
        "config".into(),
        CallbackMode::Full,
        Arc::new(|_: HookInvocation| -> HookFuture<'static, CallbackOutput> {
            Box::pin(async { Ok(CallbackOutput::Full(json!({"decision":"block"}))) })
        }),
    )
    .unwrap();
    // The peer can only finish after the reviewer returns. No timing assumption
    // about scheduling or callback completion order is needed.
    let release = Arc::new(Notify::new());
    let wait = release.clone();
    host.register_callback(
        "slow".into(),
        CallbackMode::Full,
        Arc::new(
            move |_: HookInvocation| -> HookFuture<'static, CallbackOutput> {
                let wait = wait.clone();
                Box::pin(async move {
                    wait.notified().await;
                    Ok(CallbackOutput::Full(json!({})))
                })
            },
        ),
    )
    .unwrap();
    let reports = Arc::new(RecordingSink::default());
    let (fiber, _service) = mount_with_sink(&fixture.runtime, host, vec![], reports.clone()).await;
    let engine = fixture
        .settings
        .effective_config()
        .unwrap()
        .get::<Arc<SettingsEngine>>()
        .unwrap();
    let workspace = engine.bind_workspace(fixture.binding(json!({}))).unwrap();
    let before = engine
        .read_config(&workspace, Some(ConfigSource::Project))
        .await
        .unwrap();
    let mut changes = engine.subscribe();
    std::fs::write(&file, "{}").unwrap();
    engine.refresh_external().await.unwrap();
    assert!(changes.try_recv().is_err());
    let after = engine
        .read_config(&workspace, Some(ConfigSource::Project))
        .await
        .unwrap();
    let (ConfigRead::Layer(before), ConfigRead::Layer(after)) = (before, after) else {
        panic!("expected project settings");
    };
    assert_eq!(after.layer.hash, before.layer.hash);
    assert_eq!(reports.0.lock().unwrap().len(), 1);
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), async {
        while reports.0.lock().unwrap().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("remaining hook should finish and report");
    {
        let reports = reports.0.lock().unwrap();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].outcome, HookOutcome::Blocked);
        assert_eq!(reports[1].outcome, HookOutcome::Success);
        assert_eq!(reports[0].invocation_id, reports[1].invocation_id);
    }
    engine.close_workspace(&workspace);
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}

#[tokio::test]
async fn only_internal_writes_run_config_change_after_publication() {
    let fixture = Fixture::new().await;
    let host = Arc::new(Host::default());
    let (fiber, service) = mount(&fixture.runtime, host.clone(), vec![]).await;
    std::fs::write(
        fixture.root.join(".cac/settings.json"),
        project_change_hook().to_string(),
    )
    .unwrap();
    service
        .0
        .initialize_workspace_session("session".into(), fixture.binding(json!({})))
        .await
        .unwrap();
    for origin in [ChangeOrigin::ExternalChange, ChangeOrigin::InternalWrite] {
        fixture
            .runtime
            .context()
            .notify_serial::<ConfigChanged>(
                cordis_plugin_sdk::EventRouting::GlobalOnly,
                SettingsChange {
                    target: ChangeTarget::SettingsLayer(ConfigSource::Project),
                    path: fixture.root.join(".cac/settings.json"),
                    project_root: Some(fixture.root.clone()),
                    origin,
                },
            )
            .await
            .unwrap();
        if origin == ChangeOrigin::ExternalChange {
            assert_eq!(host.calls.load(Ordering::SeqCst), 0);
        }
    }
    let inputs = host.inputs.lock().unwrap().clone();
    assert_eq!(inputs.len(), 1, "the source matcher must select the hook");
    assert_eq!(inputs[0]["source"], json!("project_settings"));
    assert_eq!(
        inputs[0]["file_path"],
        json!(fixture.root.join(".cac/settings.json"))
    );
    assert!(
        inputs[0].get("changed_keys").is_none() && inputs[0].get("config_path").is_none(),
        "3.x ConfigChange only carries source and file_path"
    );
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}

#[tokio::test]
async fn native_tool_before_waterfall_receives_hook_deny_and_ask() {
    use cordis_plugin_sdk::{DispatchMode, EventRouting};
    use core_contracts::{CallContext, CancellationToken};
    use std::time::{Duration, Instant};
    use tool_execution_contracts::{
        AskResolution, PreToolDecision, ToolAskEvent, ToolAskInput, ToolAskRequest, ToolAuthority,
        ToolBeforeEvent, ToolBeforeRequest, ToolCall, ToolCallOrigin, ToolCancellationView,
        ToolInvocationRegistration, ToolName, ToolPolicyInput, ToolRegistration, ToolSourceId,
    };

    for permission in ["deny", "ask"] {
        let fixture = Fixture::new().await;
        let host = Arc::new(Host {
            raw: HookRawOutput {
                stdout: json!({"hookSpecificOutput": {
                    "permissionDecision": permission,
                    "permissionDecisionReason": "from declarative settings"
                }})
                .to_string(),
                ..Host::default().raw
            },
            ..Host::default()
        });
        let (fiber, service) = mount(&fixture.runtime, host.clone(), vec![]).await;
        let mut flag = hooks("flag");
        flag["hooks"]["PermissionRequest"] = definition(
            "PermissionRequest",
            json!({"id":"ask","type":"callback","callback":{"mode":"Full","callbackId":"ask"}}),
        )["hooks"]["PermissionRequest"]
            .take();
        service
            .0
            .initialize_workspace_session("session".into(), fixture.binding(flag))
            .await
            .unwrap();

        let authority = ToolAuthority::new();
        let caller = authority
            .caller("agent".into(), "session".into(), vec![])
            .unwrap();
        let name = ToolName::new("fixture").unwrap();
        let registration = ToolRegistration::new(authority.root_scope(), name.clone(), 1);
        let call = Arc::new(ToolCall {
            call_id: "call".into(),
            name,
            arguments: json!({"command":"original"}),
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut origin =
            CallContext::new("request".into(), "trace".into(), deadline, "subject".into());
        origin.session_id = Some("session".into());
        let input = Arc::new(ToolPolicyInput::new(
            call,
            caller.reference(),
            Arc::new(ToolInvocationRegistration::new(
                registration.reference(),
                ToolSourceId::new("fixture").unwrap(),
            )),
            Arc::new(json!({"command":"effective"})),
            ToolCancellationView::new(CancellationToken::new()),
            ToolCallOrigin::from_context(&origin),
        ));
        let result = fixture
            .runtime
            .context()
            .with_event_routing(EventRouting::Broadcast)
            .events()
            .dispatch::<ToolBeforeEvent>(
                DispatchMode::Waterfall,
                ToolBeforeRequest::new(input.clone(), ()),
            )
            .unwrap()
            .waterfall(|_| async { Ok(PreToolDecision::Allow) })
            .await
            .unwrap();
        let reason = "from declarative settings".to_owned();
        assert_eq!(
            result,
            if permission == "deny" {
                PreToolDecision::Deny {
                    reason: reason.clone(),
                }
            } else {
                PreToolDecision::Ask {
                    reason: reason.clone(),
                }
            }
        );
        assert_eq!(host.calls.load(Ordering::SeqCst), 5);
        let ask = fixture
            .runtime
            .context()
            .with_event_routing(EventRouting::Broadcast)
            .events()
            .dispatch::<ToolAskEvent>(
                DispatchMode::Waterfall,
                ToolAskRequest::new(
                    Arc::new(ToolAskInput::new(input, vec!["policy".into()])),
                    (),
                ),
            )
            .unwrap()
            .waterfall(|_| async { Ok(AskResolution::Cancelled) })
            .await
            .unwrap();
        assert_eq!(
            ask,
            if permission == "deny" {
                AskResolution::Rejected { reason }
            } else {
                AskResolution::Cancelled
            }
        );
        assert_eq!(host.calls.load(Ordering::SeqCst), 6);

        fiber.dispose().await.unwrap();
        fixture.settings.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn native_tool_result_delivers_failure_hook_text_effects() {
    use cordis_plugin_sdk::{DispatchMode, EventRouting};
    use tool_execution_contracts::{
        ToolAuthority, ToolCall, ToolExecutionState, ToolInvocationReference, ToolInvocationResult,
        ToolName, ToolResultEvent, ToolResultNotice, ToolRuntimeError,
    };

    let fixture = Fixture::new().await;
    let host = Arc::new(Host {
        raw: HookRawOutput {
            stdout: json!({
                "systemMessage": "hook status",
                "hookSpecificOutput": {"additionalContext": "hook context"}
            })
            .to_string(),
            ..Host::default().raw
        },
        ..Host::default()
    });
    let (fiber, service) = mount(&fixture.runtime, host.clone(), vec![]).await;
    let flag = definition(
        "PostToolUseFailure",
        json!({"id":"failure","type":"callback","callback":{"mode":"Full","callbackId":"failure"}}),
    );
    service
        .0
        .initialize_workspace_session("session".into(), fixture.binding(flag))
        .await
        .unwrap();

    let context = fixture.runtime.context();
    let caller = ToolAuthority::new()
        .caller("agent".into(), "session".into(), vec![])
        .unwrap();
    let tool = Arc::new(ToolCall {
        call_id: "call".into(),
        name: ToolName::new("fixture").unwrap(),
        arguments: json!({"command":"effective"}),
    });
    // PostToolUse 在 tool.execute.after 出口同步执行（见 plugin/tool_runtime.rs）；
    // observer 只负责失败与拒绝通知，Completed 结果不再触发它。
    for (outcome, state) in [
        (Err(ToolRuntimeError::Timeout), ToolExecutionState::Unknown),
        (
            Err(ToolRuntimeError::Cancelled),
            ToolExecutionState::NotStarted,
        ),
    ] {
        let result = ToolInvocationResult::new(
            tool.clone(),
            caller.reference(),
            Some(Arc::new(tool.arguments.clone())),
            None,
            outcome,
            state,
        );
        context
            .with_event_routing(EventRouting::TargetAndAncestors(
                context.event_scope().clone(),
            ))
            .events()
            .dispatch::<ToolResultEvent>(
                DispatchMode::Parallel,
                ToolResultNotice {
                    invocation: ToolInvocationReference::new(),
                    sequence: 1,
                    result: Arc::new(result),
                },
            )
            .unwrap()
            .parallel()
            .await
            .unwrap();
    }

    {
        let effects = host.deliveries.lock().unwrap();
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].hook_id, "failure");
        assert_eq!(
            effects[0].additional_context.as_deref(),
            Some("hook context")
        );
    }
    fiber.dispose().await.unwrap();
    fixture.settings.dispose().await.unwrap();
}
