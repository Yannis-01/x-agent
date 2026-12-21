#[tokio::test]
async fn model_events_and_sdk_message_enter_the_bound_workspace_sse_journal() {
    check_model_delivery(core_runtime_services::lifecycle::LaunchMode::NonInteractiveCli).await;
}

#[tokio::test]
async fn sdk_message_follows_late_settings_and_live_changes() {
    check_model_delivery(core_runtime_services::lifecycle::LaunchMode::Interactive).await;
}

async fn check_model_delivery(mode: core_runtime_services::lifecycle::LaunchMode) {
    use agent_event_journal::{EventJournal, EventView};
    use cac_llm_contracts::events::{envelope, tag_model_session};
    use codeagent_plugin_core_primitives::LaunchContextPlugin;
    use codeagent_plugin_sdk_integration::plugin::public_events::PublicEventAdapterConfig;
    use codeagent_plugin_sdk_integration::sse_event_bus::{
        EventBusOptions, SseEventBusConfig, SseEventBusPlugin,
    };
    use core_contracts::{ErrorCategory, structured_model::CallFailure};
    use core_runtime_services::event_scopes::{
        EventScopesService, SessionVisibility, normalize_workspace,
    };
    use model_access_contracts::events::{
        ModelCallResult, SessionModelResultReady, SessionModelResultReadyEvent,
    };
    use std::sync::Arc;

    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let launch = context.plugin(LaunchContextPlugin, mode).await.unwrap();
    launch.ready().await.unwrap();
    let owner = context
        .plugin(crate::service::event_scopes::EventScopesPlugin, ())
        .await
        .unwrap();
    owner.ready().await.unwrap();
    let scopes = context
        .get::<EventScopesService>()
        .unwrap()
        .call(|service, _| service.clone())
        .unwrap();
    let journal = Arc::new(EventJournal::temporary().unwrap());
    let bridge = context
        .plugin(
            SseEventBusPlugin,
            SseEventBusConfig {
                catalog: crate::service::public_events::catalog().unwrap(),
                output: None,
                scopes: Some(Arc::new(scopes.clone())),
                options: EventBusOptions {
                    journal: Some(journal.clone()),
                    ..EventBusOptions::default()
                },
            },
        )
        .await
        .unwrap();
    bridge.ready().await.unwrap();
    let adapter = context
        .plugin(
            super::super::PublicEventAdaptersPlugin,
            PublicEventAdapterConfig::default(),
        )
        .await
        .unwrap();
    adapter.ready().await.unwrap();
    let catalog = context
        .plugin(
            codeagent_plugin_cac_llm::CacLlmPlugin,
            core_contracts::ModelRef {
                provider_id: Some("test".into()),
                model_id: "m".into(),
            },
        )
        .await
        .unwrap();
    catalog.ready().await.unwrap();
    let runtime_plugin = context
        .plugin(codeagent_plugin_cac_llm::LlmRuntimePlugin, ())
        .await
        .unwrap();
    runtime_plugin.ready().await.unwrap();
    let workspace = normalize_workspace(
        &std::env::temp_dir()
            .join("sse-sdk-message")
            .to_string_lossy(),
    )
    .unwrap();
    let session = scopes
        .0
        .bind_session("bound", &workspace, 1, SessionVisibility::Public)
        .unwrap();
    let event = |session_id: &str| {
        let result = envelope::<SessionModelResultReadyEvent, _>(
            "cac-llm",
            SessionModelResultReady {
                model_request_id: "request".into(),
                model_id: "model".into(),
                result: ModelCallResult::Failed(
                    CallFailure::from(ErrorCategory::Timeout).to_public_error(),
                ),
            },
        )
        .with_visibility(SessionModelResultReadyEvent::VISIBILITY)
        .with_session_id(session_id);
        tag_model_session(result, Some(&session))
    };
    // In interactive mode the mapping is already installed when Settings starts.
    // 切换开关也会发布进程级配置事件。排除它，仍检查所有工作区是否泄漏模型事件。
    let model_records = |view: EventView| {
        journal
            .read(&view, 0, 64)
            .unwrap()
            .records
            .into_iter()
            .filter(|record| record.event.event_type != "global.config.updated")
            .collect::<Vec<_>>()
    };
    // Exercise the real settings backend, isolated from the user's settings.
    let home = tempfile::tempdir().unwrap();
    if !mode.is_non_interactive() {
        use codeagent_plugin_configuration_and_feature_flags::{
            SettingsPlugin, settings::SettingsPaths,
        };
        use configuration_and_feature_flags_contracts::{
            services::{ChangeOrigin, ChangeTarget, ConfigChanged, SettingsChange, SettingsWriter},
            settings::{ConfigSource, SettingsMutation},
        };
        context
            .parallel::<SessionModelResultReadyEvent>(event("bound"))
            .await
            .unwrap();
        assert_eq!(model_records(EventView::global(None)).len(), 0);
        let paths = SettingsPaths {
            user_dir: home.path().join("user"),
            home_dir: home.path().to_owned(),
            additional_dir: None,
        };
        let file = paths.user_dir.join("settings.json");
        let settings = context.plugin(SettingsPlugin, Some(paths)).await.unwrap();
        settings.ready().await.unwrap();
        let writer = context.get::<SettingsWriter>().unwrap();
        for enabled in [true, false, true] {
            writer
                .call_async(|service, _| async move {
                    let fields = [("emitSdkMessage".to_owned(), enabled.into())].into();
                    service
                        .for_owner(codeagent_plugin_cac_llm::PLUGIN_ID)
                        .write_user(SettingsMutation::Patch(fields), None)
                        .await
                })
                .await
                .unwrap()
                .unwrap();
            // Await the listener instead of racing the asynchronous settings notifier.
            context
                .parallel::<ConfigChanged>(SettingsChange {
                    target: ChangeTarget::SettingsLayer(ConfigSource::User),
                    path: file.clone(),
                    project_root: None,
                    origin: ChangeOrigin::InternalWrite,
                })
                .await
                .unwrap();
            if !enabled {
                context
                    .parallel::<SessionModelResultReadyEvent>(event("bound"))
                    .await
                    .unwrap();
                assert_eq!(model_records(EventView::global(None)).len(), 0);
            }
        }
    }
    context
        .parallel::<SessionModelResultReadyEvent>(event("bound"))
        .await
        .unwrap();
    use model_access_contracts::events as model;
    use model_providers_contracts::events as providers;
    let lost = envelope::<providers::SessionModelPermissionLostEvent, _>(
        "cac-llm",
        providers::SessionModelPermissionLost {
            model: "fixture".into(),
            reason: providers::PermissionLossReason::ModelNotInCatalog,
            message: "unavailable".into(),
        },
    )
    .with_session_id("bound")
    .with_visibility(providers::SessionModelPermissionLostEvent::VISIBILITY);
    let lost = tag_model_session(lost, Some(&session));
    context
        .parallel::<providers::SessionModelPermissionLostEvent>(lost)
        .await
        .unwrap();
    let retry = envelope::<model::SessionRetryScheduledEvent, _>(
        "cac-llm",
        model::SessionRetryScheduled {
            model_request_id: "internal".into(),
            retry_number: 1,
            max_retries: 2,
            delay_ms: 500,
            error_category: ErrorCategory::RateLimited,
        },
    )
    .with_session_id("bound")
    .with_visibility(model::SessionRetryScheduledEvent::VISIBILITY);
    let retry = tag_model_session(retry, Some(&session));
    let retry_id = retry.uuid.clone();
    let retry_time = retry.timestamp.clone();
    context
        .parallel::<model::SessionRetryScheduledEvent>(retry.clone())
        .await
        .unwrap();
    // 同一条重试事实重放，按原始 UUID 去重。
    context
        .parallel::<model::SessionRetryScheduledEvent>(retry)
        .await
        .unwrap();
    let records = model_records(EventView::workspace(workspace.clone()));
    assert_eq!(records.len(), 3);
    let loss = &records[1].event;
    assert_eq!(
        loss.event_type,
        "cac-llm/public.session.model_permission_lost"
    );
    assert_eq!(loss.session_id.as_deref(), Some("bound"));
    assert_eq!(
        loss.payload,
        serde_json::json!({
            "model":"fixture", "reason":"model_not_in_catalog", "message":"unavailable"
        })
    );
    let retry = &records[2].event;
    assert_eq!(retry.event_type, "cac-llm/public.session.retry_scheduled");
    assert_eq!(retry.session_id.as_deref(), Some("bound"));
    let saved = records[2].envelope.as_ref().unwrap();
    assert_eq!(saved.uuid, retry_id);
    assert_eq!(saved.timestamp, retry_time);
    assert_eq!(saved.source.as_deref(), Some("cac-llm"));
    assert_eq!(saved.workspace.as_deref(), Some(workspace.as_str()));
    assert!(retry.payload.get("kind").is_none());
    assert_eq!(retry.payload["retry_number"], 1);
    assert!(retry.payload.get("sessionID").is_none());
    assert!(retry.payload.get("model_request_id").is_none());
    assert_eq!(
        records[0].event.event_type,
        "cac-llm/public.session.model_result_ready"
    );
    assert_eq!(records[0].event.session_id.as_deref(), Some("bound"));
    assert_eq!(records[0].event.payload["kind"], "failed");
    for record in &records {
        use sdk_integration_contracts::services::sse_output::{SseOutputFrame, SseOutputService};
        let event = record.public_event().unwrap();
        let frame = SseOutputFrame::Data {
            event,
            fact_id: "test:1".into(),
            parent_session_id: None,
            global: false,
        };
        let wire = context
            .get::<SseOutputService>()
            .unwrap()
            .call(|service, _| service.0.convert(&frame))
            .unwrap()
            .unwrap();
        let _: core_wire::events::event::Event = serde_json::from_value(wire.data.clone()).unwrap();
        let p = &wire.data["properties"];
        match wire.event.as_str() {
            "session.error" => {
                assert_eq!(p["retry"], true);
                assert_eq!(p["final"], false);
                assert_eq!(p["retryDelayMs"], 500.0);
            }
            "model.permission.lost" => assert_eq!(p["session_id"], "bound"),
            "sdk.message" => assert_eq!(p["message"]["type"], "assistant_error"),
            other => panic!("unexpected {other}"),
        }
    }
    let _ = context
        .parallel::<SessionModelResultReadyEvent>(event("unbound"))
        .await;
    assert_eq!(model_records(EventView::global(None)).len(), 3);
    // A pending request cannot publish into a newer binding with the same ID.
    let delayed = event("bound");
    scopes
        .0
        .bind_session("bound", &workspace, 2, SessionVisibility::Public)
        .unwrap();
    context
        .parallel::<SessionModelResultReadyEvent>(delayed)
        .await
        .unwrap();
    assert_eq!(model_records(EventView::global(None)).len(), 3);
}
