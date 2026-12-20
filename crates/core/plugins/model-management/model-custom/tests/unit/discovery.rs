use super::*;
use crate::CustomModels;
use codeagent_plugin_cac_llm::HttpsModelGateway;
use codeagent_plugin_storage::{
    LocalFileBackend, LocalJsonlBackend, LocalSqliteBackend, StorageConfig,
};
use serde_json::json;
use std::{fs, path::Path};
use storage_contracts::services::StorageService;
use tokio::net::TcpListener;

const PROVIDER: &str = "volcano";
const DEFAULT: &str = "test-default";
const CACHED: &str = "cache-only-model";
const MANUAL: &str = "test-manual";

fn settings_discovery(profile: &str) -> Arc<RemoteModelsFetcher> {
    use crate::CustomSettings;

    let settings = json!({
        "model": "historical",
        "enterprise": {"providers": {(PROVIDER): {
            "apiBaseUrl":"https://example.test/v1", "apiKey":"fixture", "protocol":profile,
            "mainModel":DEFAULT, "smallModel":"small", "deepModel":"deep", "vlModel":"vision",
            "configuredModels":[MANUAL, DEFAULT], "excludedModels":["excluded"],
            "modelCapabilities":{"metadata-only":{"contextWindow":4096}},
            "modelDefaults":{"defaults-only":{"temperature":0.5}}
        }}}
    })
    .to_string();
    CustomSettings::parse(Some(settings.as_bytes()), None)
        .unwrap()
        .prepare_models_with_request_options(
            |protocol, url, key, _| {
                Ok(Arc::new(HttpsModelGateway::with_profile(
                    url,
                    key,
                    protocol.profile(),
                    codeagent_plugin_cac_llm::HttpsCodecRegistry::builtins(),
                )?))
            },
            |_| unreachable!(),
            false,
            true,
            |_| true,
        )
        .unwrap()
        .unwrap()
        .1
        .pop()
        .unwrap()
        .discovery
        .unwrap()
}

#[test]
fn filtered_discovery_preserves_only_explicit_models_and_their_roles() {
    let fetcher = settings_discovery("openai-responses");
    let ModelSource::Settings { manual, .. } = &fetcher.source else {
        unreachable!()
    };
    let snapshot = CatalogSnapshot {
        models: vec![CACHED.into(), "excluded".into(), MANUAL.into()],
        discovery_profile: Some("openai-responses".into()),
        fetched_at: Some(OffsetDateTime::now_utc()),
        ..CatalogSnapshot::default()
    };
    let registration = fetcher.registration(&snapshot).unwrap();
    assert_eq!(
        registration.info.models,
        [DEFAULT, "small", "deep", "vision", MANUAL, CACHED]
    );
    for (id, adapter) in &manual.adapters {
        assert_eq!(
            registration.adapters[id].model_roles(),
            adapter.model_roles()
        );
    }
    let row = fetcher.row(&snapshot, &registration).unwrap();
    let restored = fetcher.restore(&row).unwrap();
    assert!(fetcher.is_fresh(&restored));
    assert_eq!(restored.models, [CACHED, MANUAL]);
    assert_eq!(
        fetcher.registration(&restored).unwrap().info.models,
        registration.info.models
    );
}

#[test]
fn old_catalogs_refresh_early_and_filtered_catalogs_do_not_cross_profiles() {
    let chat = settings_discovery("openai");
    let responses = settings_discovery("openai-responses");
    let mut snapshot = CatalogSnapshot {
        models: vec![CACHED.into()],
        fetched_at: Some(OffsetDateTime::now_utc()),
        ..CatalogSnapshot::default()
    };
    let registration = chat.registration(&snapshot).unwrap();
    let legacy = chat.row(&snapshot, &registration).unwrap();
    let fallback = chat.restore(&legacy).unwrap();
    assert!(!chat.is_fresh(&fallback));
    assert!(
        chat.registration(&fallback)
            .unwrap()
            .adapters
            .contains_key(CACHED)
    );
    snapshot.discovery_profile = Some("openai-chat".into());
    let filtered = chat.row(&snapshot, &registration).unwrap();
    assert!(chat.is_fresh(&chat.restore(&filtered).unwrap()));
    let switched = responses.restore(&filtered).unwrap();
    assert!(!responses.is_fresh(&switched));
    assert!(switched.models.is_empty());
    assert!(
        responses
            .registration(&switched)
            .unwrap()
            .adapters
            .contains_key(DEFAULT)
    );
}

#[test]
fn catalog_preserves_discovered_thinking_formats_and_settings_take_precedence() {
    use crate::CustomSettings;

    const BASE: &str = "https://example.test/v1";
    const EXCLUDED: &str = "test-excluded";
    for (provider_format, model_format, effective) in [
        (None, None, ThinkingFormat::OpenAi),
        (Some("deepseek"), None, ThinkingFormat::DeepSeek),
        (Some("deepseek"), Some("qwen"), ThinkingFormat::Qwen),
    ] {
        let mut provider = json!({
            "apiBaseUrl": BASE,
            "apiKey": "fixture",
            "mainModel": DEFAULT,
            "excludedModels": [EXCLUDED]
        });
        if let Some(format) = provider_format {
            provider["thinkingFormat"] = json!(format);
        }
        if let Some(format) = model_format {
            provider["modelDefaults"] = json!({(DEFAULT): {"thinkingFormat": format}});
        }
        let settings = json!({"enterprise": {"providers": {(PROVIDER): provider}}}).to_string();
        let (_, mut registrations) = CustomSettings::parse(Some(settings.as_bytes()), None)
            .unwrap()
            .prepare_models_with_request_options(
                |_, url, key, _| Ok(Arc::new(HttpsModelGateway::new(url, key)?)),
                |_| unreachable!("fixture uses a plaintext key"),
                false,
                true,
                |profile| profile == "openai-chat",
            )
            .unwrap()
            .unwrap();
        let manual = registrations.pop().unwrap();
        let fetcher = manual.discovery.as_ref().unwrap();
        let snapshot = CatalogSnapshot {
            models: vec![DEFAULT.into(), EXCLUDED.into()],
            thinking_formats: BTreeMap::from([
                (DEFAULT.into(), ThinkingFormat::OpenAi),
                (EXCLUDED.into(), ThinkingFormat::DeepSeek),
            ]),
            fetched_at: Some(OffsetDateTime::now_utc()),
            discovery_profile: Some("openai-chat".into()),
        };
        let registered = fetcher.registration(&snapshot).unwrap();
        assert!(!registered.adapters.contains_key(EXCLUDED));
        assert_eq!(registered.info.models, [DEFAULT]);
        let row = fetcher.row(&snapshot, &registered).unwrap();
        let restored = decode_row(&row).unwrap();
        assert_eq!(restored.models, [DEFAULT]);
        assert_eq!(
            restored.thinking_formats,
            BTreeMap::from([(DEFAULT.into(), ThinkingFormat::OpenAi)]),
        );
        let restored = fetcher.registration(&restored).unwrap();
        let adapter = &restored.adapters[DEFAULT];
        let expected = HttpsModelGateway::new(BASE, "fixture")
            .unwrap()
            .model_with_defaults(
                DEFAULT,
                ModelDefaults {
                    thinking_format: Some(effective),
                    ..ModelDefaults::default()
                },
                None,
            )
            .unwrap();
        assert_eq!(
            adapter_config_digest(&adapter.identity()),
            adapter_config_digest(&expected.identity()),
        );
        assert_eq!(
            adapter.model_roles(),
            manual.adapters[DEFAULT].model_roles()
        );
    }
}

#[test]
fn settings_headers_partition_discovery_cache_without_changing_legacy_keys() {
    use crate::CustomSettings;

    let base_url = "https://example.test/v1";
    let declare = |headers: serde_json::Value| {
        let settings = json!({"enterprise":{"providers":{(PROVIDER):{
            "apiBaseUrl":base_url,"apiKey":"fixture","mainModel":DEFAULT,"headers":headers
        }}}})
        .to_string();
        let (_, mut registrations) = CustomSettings::parse(Some(settings.as_bytes()), None)
            .unwrap()
            .prepare_models_with_request_options(
                |_, url, key, _| Ok(Arc::new(HttpsModelGateway::new(url, key)?)),
                |_| unreachable!("fixture uses a plaintext key"),
                false,
                true,
                |profile| profile == "openai-chat",
            )
            .unwrap()
            .unwrap();
        registrations
            .pop()
            .unwrap()
            .discovery
            .unwrap()
            .cache_key
            .clone()
    };

    let legacy = declare(json!({}));
    let tenant_a = declare(json!({"X-Gateway-Tenant":"alpha"}));
    let tenant_b = declare(json!({"X-Gateway-Tenant":"beta"}));
    assert_eq!(legacy, cache_key(base_url, "fixture", PROVIDER));
    assert_ne!(tenant_a, legacy);
    assert_ne!(tenant_a, tenant_b);
    assert_eq!(tenant_a, declare(json!({"X-Gateway-Tenant":"alpha"})));
}

#[test]
fn discovered_model_settings_apply_and_change_the_publication_snapshot() {
    use crate::{CustomSettings, replace_provider_snapshots};
    use std::collections::BTreeMap;

    let declare = |context_window| {
        let settings = json!({"enterprise":{"providers":{(PROVIDER):{
            "apiBaseUrl":"https://127.0.0.1:1/v1","apiKey":"fixture","mainModel":DEFAULT,
            "modelCapabilities":{(CACHED):{"contextWindow":context_window,"maxOutputTokens":64}}
        }}}})
        .to_string();
        CustomSettings::parse(Some(settings.as_bytes()), None)
            .unwrap()
            .prepare_models_with_request_options(
                |_, url, key, _| Ok(Arc::new(HttpsModelGateway::new(url, key)?)),
                |_| unreachable!("fixture uses a plaintext key"),
                false,
                true,
                |profile| profile == "openai-chat",
            )
            .unwrap()
            .unwrap()
            .1
    };

    let original = declare(4096);
    let discovered = original[0]
        .discovery
        .as_ref()
        .unwrap()
        .registration(&CatalogSnapshot {
            models: vec![CACHED.into()],
            ..CatalogSnapshot::default()
        })
        .unwrap();
    let original_capabilities = discovered.adapters[CACHED].model_capabilities();
    assert_eq!(original_capabilities.context_window, Some(4096));
    assert_eq!(original_capabilities.max_output_tokens, Some(64));
    assert_eq!(
        discovered.adapters[DEFAULT]
            .model_capabilities()
            .context_window,
        None
    );

    let mut published = replace_provider_snapshots(original, &BTreeMap::new(), None, None).unwrap();
    published.get_mut(PROVIDER).unwrap().registration = discovered;
    let unchanged = replace_provider_snapshots(declare(4096), &published, None, None).unwrap();
    assert!(
        unchanged[PROVIDER]
            .registration
            .adapters
            .contains_key(CACHED)
    );

    let modified = declare(8192);
    let updated = modified[0]
        .discovery
        .as_ref()
        .unwrap()
        .registration(&CatalogSnapshot {
            models: vec![CACHED.into()],
            ..CatalogSnapshot::default()
        })
        .unwrap();
    let replacement = replace_provider_snapshots(modified, &published, None, None).unwrap();
    assert!(!Arc::ptr_eq(
        published[PROVIDER].discovery.as_ref().unwrap(),
        replacement[PROVIDER].discovery.as_ref().unwrap(),
    ));
    assert_eq!(
        updated.adapters[CACHED].model_capabilities().context_window,
        Some(8192)
    );
}

fn discovery(
    directory: &Path,
    base_url: &str,
    key: &str,
    manual_models: &[&str],
) -> RemoteModelsFetcher {
    let config_path = directory.join("models.json");
    let config = json!({
        "default": {"provider_id":PROVIDER, "model_id":DEFAULT},
        "providers": [{"kind":PROVIDER, "base_url":base_url, "models":manual_models}],
    });
    fs::write(&config_path, config.to_string()).unwrap();
    RemoteModelsFetcher {
        source: ModelSource::Explicit(CustomModelConfig::load(&config_path).unwrap()),
        gateway: Arc::new(HttpsModelGateway::new(base_url, key).unwrap()),
        cache_key: cache_key(base_url, key, PROVIDER),
    }
}

fn catalog(directory: &Path) -> Arc<CatalogDatabase> {
    let config = StorageConfig::default();
    let service = StorageService::new(
        Arc::new(LocalSqliteBackend::new(config.clone()).unwrap()),
        Arc::new(LocalJsonlBackend::new(config.clone()).unwrap()),
        Arc::new(LocalFileBackend::new(config).unwrap()),
    );
    Arc::new(CatalogDatabase::new(
        Arc::new(service),
        directory.join("model-catalog.sqlite"),
    ))
}

#[tokio::test]
async fn catalog_snapshot_survives_reopen_without_contacting_the_gateway() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("https://{}/v1", listener.local_addr().unwrap());
    let foreign_scope = ModelRouteScope::new("owner", Some("project".into()));
    let database = catalog(directory.path());
    let fetcher = Arc::new(discovery(
        directory.path(),
        &base_url,
        "seed-key",
        &[MANUAL],
    ));
    let snapshot = CatalogSnapshot {
        models: vec![CACHED.into()],
        fetched_at: Some(OffsetDateTime::now_utc() - Duration::minutes(5)),
        ..CatalogSnapshot::default()
    };
    let fetched_at = snapshot.fetched_at.unwrap().format(&Rfc3339).unwrap();
    let registration = fetcher.registration(&snapshot).unwrap();
    let first = ActiveModelDiscovery::new(fetcher.clone(), Some(database.clone()), None);
    let row = fetcher.row(&snapshot, &registration).unwrap();
    assert!(database.write(&first.key, &row, || true).await.unwrap());
    let row = database.read(&first.key).await.unwrap().unwrap();
    assert_eq!(row.fetched_at.as_deref(), Some(fetched_at.as_str()));
    assert_eq!(registration.info.models, [CACHED, DEFAULT, MANUAL]);
    let scope_key = CatalogKey::new(&fetcher.cache_key, Some(&foreign_scope));
    assert!(database.read(&scope_key).await.unwrap().is_none());
    let payload: serde_json::Value = serde_json::from_str(&row.payload).unwrap();
    assert_eq!(payload["schema_version"], 1);
    assert_eq!(payload["models"][0]["modelId"], CACHED);
    assert_eq!(payload["models"][0]["discovered"], true);
    assert_eq!(payload["models"][2]["modelId"], MANUAL);
    assert_eq!(payload["models"][2]["discovered"], false);
    database.close().await.unwrap();

    let database = catalog(directory.path());
    let fetcher = Arc::new(discovery(directory.path(), &base_url, "seed-key", &[]));
    let second = ActiveModelDiscovery::new(fetcher, Some(database.clone()), None);
    let registration = tokio::time::timeout(std::time::Duration::from_secs(2), second.prepare())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(registration.info.models, [CACHED, DEFAULT]);
    second.persist_initial(&registration).await;
    let updated = database.read(&second.key).await.unwrap().unwrap();
    assert_eq!(updated.fetched_at, row.fetched_at);
    assert_ne!(updated.payload, row.payload);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
    let rotated = discovery(directory.path(), &base_url, "rotated-key", &[]);
    assert!(
        database
            .read(&CatalogKey::new(&rotated.cache_key, None))
            .await
            .unwrap()
            .is_none()
    );
    database.close().await.unwrap();
}

#[tokio::test]
async fn cold_gateway_failure_persists_configured_models_with_no_fetch_time() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("https://{}/v1", listener.local_addr().unwrap());
    let unavailable = tokio::spawn(async move {
        drop(listener.accept().await.unwrap());
    });
    let fetcher = Arc::new(discovery(
        directory.path(),
        &base_url,
        "seed-key",
        &[MANUAL, DEFAULT],
    ));
    let database = catalog(directory.path());
    let active = ActiveModelDiscovery::new(fetcher, Some(database.clone()), None);
    let registration = tokio::time::timeout(std::time::Duration::from_secs(2), active.prepare())
        .await
        .unwrap()
        .unwrap();
    // TLS initialization may fail before TCP connect (e.g. no usable roots).
    // In either case discovery has finished and the cached fallback must survive.
    unavailable.abort();
    if let Err(error) = unavailable.await {
        assert!(error.is_cancelled());
    }

    assert_eq!(registration.info.default_model, DEFAULT);
    assert_eq!(registration.info.models, [DEFAULT, MANUAL]);
    active.persist_initial(&registration).await;
    let row = database.read(&active.key).await.unwrap().unwrap();
    assert!(row.fetched_at.is_none());
    assert!(decode_row(&row).unwrap().models.is_empty());
    database.close().await.unwrap();
}

#[test]
fn expired_and_future_timestamps_are_never_fresh() {
    let now = OffsetDateTime::now_utc();
    for fetched_at in [now - CACHE_TTL, now + Duration::hours(1)] {
        let snapshot = CatalogSnapshot {
            models: vec![DEFAULT.into()],
            fetched_at: Some(fetched_at),
            ..CatalogSnapshot::default()
        };
        assert!(!snapshot.is_fresh(now));
    }
}

#[test]
fn cli_catalog_is_read_for_the_matching_key_and_keeps_its_timestamp() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join(".cac.json");
    let key = cache_key("https://example.test/v1", "secret", PROVIDER);
    let timestamp = 1_700_000_000_123_i64;
    fs::write(
        &path,
        json!({"providerModelsCache": {(&key): {"models": [DEFAULT, CACHED], "timestamp": timestamp}}})
            .to_string(),
    )
    .unwrap();
    let legacy = read_cli_cache(&path, &key).unwrap();
    assert_eq!(legacy.models, [DEFAULT, CACHED]);
    assert_eq!(
        legacy.fetched_at.unwrap().unix_timestamp_nanos(),
        i128::from(timestamp) * 1_000_000
    );
    assert!(read_cli_cache(&path, "another-provider").is_none());
}

struct ControlledGateway {
    calls: std::sync::atomic::AtomicUsize,
    started: tokio::sync::Notify,
    respond: tokio::sync::Notify,
}

impl CustomModelGateway for ControlledGateway {
    fn list_models(&self) -> core_contracts::ModelListFuture<'_> {
        Box::pin(async move {
            let order = self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if order == 0 {
                self.started.notify_one();
                self.respond.notified().await;
                return Err(io::ErrorKind::TimedOut.into());
            }
            Ok(vec![CACHED.into()])
        })
    }

    fn model_adapter(&self, id: &str) -> io::Result<Arc<dyn core_contracts::ModelAdapter>> {
        HttpsModelGateway::new("https://127.0.0.1:1/v1", "seed-key")?.model_adapter(id)
    }
}

#[tokio::test]
async fn concurrent_reads_use_stale_catalog_and_failed_refresh_backs_off() {
    use crate::CustomModelPlugin;
    use codeagent_plugin_cac_llm::CacLlmPlugin;
    use cordis_plugin_sdk::{PreparedPlugin, Runtime};
    use model_access_contracts::services::LlmRuntime;
    use std::sync::atomic::Ordering;
    use std::time::Duration as Wait;

    let directory = tempfile::tempdir().unwrap();
    let mut fetcher = discovery(
        directory.path(),
        "https://127.0.0.1:1/v1",
        "seed-key",
        &[MANUAL],
    );
    let gateway = Arc::new(ControlledGateway {
        calls: Default::default(),
        started: Default::default(),
        respond: Default::default(),
    });
    fetcher.gateway = gateway.clone();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    let catalog = context
        .spawn(
            PreparedPlugin::prepare(
                CacLlmPlugin,
                core_contracts::ModelRef {
                    provider_id: Some(PROVIDER.into()),
                    model_id: DEFAULT.into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let custom = context
        .spawn(
            PreparedPlugin::prepare(
                CustomModelPlugin,
                fetcher
                    .registration(&CatalogSnapshot::default())
                    .unwrap()
                    .into(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let service = context.get::<CustomModels>().unwrap();
    let llm = context.get::<LlmRuntime>().unwrap();
    let active = ActiveModelDiscovery::new(Arc::new(fetcher), None, None);
    {
        let mut current = active.current.lock().await;
        current.initialized = true;
        current.snapshot.fetched_at = Some(OffsetDateTime::now_utc() - CACHE_TTL);
    }
    let publish = |registration| {
        service
            .call(|models, _| models.update_catalog(registration, 0))
            .unwrap()
    };
    let model_ids = || {
        llm.call(|runtime, _| runtime.providers()[0].models.clone())
            .unwrap()
    };
    tokio::join!(active.refresh_if_expired(publish), async {
        gateway.started.notified().await;
        tokio::time::timeout(Wait::from_millis(200), active.refresh_if_expired(publish))
            .await
            .expect("a second reader should not wait for the gateway");
        assert_eq!(model_ids(), [DEFAULT, MANUAL]);
        gateway.respond.notify_one();
    });
    active.refresh_if_expired(publish).await;
    assert_eq!(gateway.calls.load(Ordering::Relaxed), 1);
    assert_eq!(model_ids(), [DEFAULT, MANUAL]);

    active
        .refresh(RefreshMode::Periodic, publish)
        .await
        .unwrap();
    assert_eq!(gateway.calls.load(Ordering::Relaxed), 1);
    let queued = tokio::time::Instant::now();
    active
        .refresh(RefreshMode::Force(queued), publish)
        .await
        .unwrap();
    // Another workspace requesting this deployment before the first
    // publication joins that fetch, even when it was queued behind it.
    active
        .refresh(RefreshMode::Force(queued), publish)
        .await
        .unwrap();
    assert_eq!(gateway.calls.load(Ordering::Relaxed), 2);
    assert_eq!(model_ids(), [CACHED, DEFAULT, MANUAL]);
    active.refresh_if_expired(publish).await;
    assert_eq!(gateway.calls.load(Ordering::Relaxed), 2);
    for periodic in [true, false] {
        tokio::time::sleep(Wait::from_millis(2)).await;
        let mode = if periodic {
            RefreshMode::Periodic
        } else {
            RefreshMode::Force(tokio::time::Instant::now())
        };
        active
            .refresh(mode, |_| {
                panic!("unchanged catalogs must not replace adapters")
            })
            .await
            .unwrap();
    }
    assert_eq!(gateway.calls.load(Ordering::Relaxed), 4);
    custom.dispose().await.unwrap();
    catalog.dispose().await.unwrap();
}

#[tokio::test]
async fn project_catalogs_isolate_defaults_for_the_same_provider_and_credential() {
    use crate::CustomSettings;

    let directory = tempfile::tempdir().unwrap();
    let database = catalog(directory.path());
    let registration = |temperature| {
        let settings = json!({"enterprise": {"providers": {(PROVIDER): {
            "apiBaseUrl": "https://gateway.example/v1",
            "apiKey": "fixture-key",
            "mainModel": DEFAULT,
            "modelCapabilities": {(DEFAULT): {"contextWindow": 32000, "maxOutputTokens": 4096}},
            "modelDefaults": {(DEFAULT): {"temperature": temperature, "max_output_tokens": 2048}}
        }}}})
        .to_string();
        CustomSettings::parse(Some(settings.as_bytes()), None)
            .unwrap()
            .prepare_models_with_request_options(
                |_, url, key, _| Ok(Arc::new(HttpsModelGateway::new(url, key)?)),
                |_| unreachable!("fixture uses a plaintext credential"),
                false,
                true,
                |profile| profile == "openai-chat",
            )
            .unwrap()
            .unwrap()
            .1
            .pop()
            .unwrap()
    };
    let first_scope = ModelRouteScope::new("alice", Some("project-a".into()));
    let second_scope = ModelRouteScope::new("alice", Some("project-b".into()));
    let first = ActiveModelDiscovery::new(
        registration(0.3).discovery.unwrap(),
        Some(database.clone()),
        Some(&first_scope),
    );
    let second = ActiveModelDiscovery::new(
        registration(0.9).discovery.unwrap(),
        Some(database.clone()),
        Some(&second_scope),
    );
    assert_eq!(first.fetcher.cache_key, second.fetcher.cache_key);
    for discovery in [&first, &second] {
        discovery.restore_if_pending(|_| Ok(())).await;
    }
    for (discovery, temperature) in [(&first, 0.3), (&second, 0.9)] {
        let row = database.read(&discovery.key).await.unwrap().unwrap();
        let payload: serde_json::Value = serde_json::from_str(&row.payload).unwrap();
        assert_eq!(row.fetched_at, None);
        assert_eq!(payload["models"][0]["context"], 32000);
        assert_eq!(payload["models"][0]["output"], 4096);
        assert_eq!(
            payload["models"][0]["modelParam"],
            json!({"temperature": temperature, "max_output_tokens": 2048})
        );
        assert!(!row.payload.contains("fixture-key"));
    }
    first.retire();
    let replacement = ActiveModelDiscovery::new(
        registration(0.6).discovery.unwrap(),
        Some(database.clone()),
        Some(&first_scope),
    );
    replacement.restore_if_pending(|_| Ok(())).await;
    let after = database.read(&first.key).await.unwrap().unwrap();
    let payload: serde_json::Value = serde_json::from_str(&after.payload).unwrap();
    assert_eq!(payload["models"][0]["modelParam"]["temperature"], 0.6);
    assert!(
        !database
            .write(&first.key, &after, || first.is_active())
            .await
            .unwrap()
    );
    database.close().await.unwrap();
}

#[test]
fn refresh_outcome_combines_provider_and_workspace_successes() {
    let failure = || Err(io::Error::other("unavailable"));
    let mut user = RefreshReport::default();
    user.add([failure(), Ok(())]);
    assert!(user.finish(Default::default()).is_ok());
    let mut user = RefreshReport::default();
    user.add([failure()]);
    let mut project = RefreshReport::default();
    project.add([Ok(())]);
    assert!(user.finish(project).is_ok());
    let mut failed = RefreshReport::default();
    failed.add([failure(), failure()]);
    assert!(failed.finish(Default::default()).is_err());
    assert!(RefreshReport::default().finish(Default::default()).is_ok());
}
