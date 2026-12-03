use super::*;
use crate::CustomModels;
use codeagent_plugin_model_providers::HttpsModelGateway;
use codeagent_plugin_session_management::storage::SqliteStore;
use cordis_plugin_sdk::sdk::PropertyContextExt as _;
use serde_json::json;
use tokio::net::TcpListener;

const PROVIDER: &str = "volcano";
const DEFAULT: &str = "test-default";
const CACHED: &str = "cache-only-model";
const MANUAL: &str = "test-manual";

#[test]
fn discovered_model_settings_apply_and_change_the_publication_snapshot() {
    use crate::{CustomSettings, replace_provider_snapshots};
    use std::collections::BTreeMap;

    let directory = tempfile::tempdir().unwrap();
    let cache = Arc::new(SqliteStore::open(directory.path().join("catalog.sqlite")).unwrap());
    let declare = |context_window| {
        let settings = json!({"enterprise":{"providers":{(PROVIDER):{
            "apiBaseUrl":"https://127.0.0.1:1/v1","apiKey":"fixture","mainModel":DEFAULT,
            "modelCapabilities":{(CACHED):{"contextWindow":context_window,"maxOutputTokens":64}}
        }}}})
        .to_string();
        CustomSettings::parse(Some(settings.as_bytes()), None)
            .unwrap()
            .prepare_models(
                |_, url, key| Ok(Arc::new(HttpsModelGateway::new(url, key)?)),
                |_| unreachable!("fixture uses a plaintext key"),
                false,
                Some(cache.clone()),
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
        .registration(&[CACHED.into()])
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

    let mut published = replace_provider_snapshots(original, &BTreeMap::new()).unwrap();
    published.get_mut(PROVIDER).unwrap().registration = discovered;
    let unchanged = replace_provider_snapshots(declare(4096), &published).unwrap();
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
        .registration(&[CACHED.into()])
        .unwrap();
    let replacement = replace_provider_snapshots(modified, &published).unwrap();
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
        cache: Arc::new(SqliteStore::open(directory.join("catalog.sqlite")).unwrap()),
        cache_key: cache_key(base_url, key, PROVIDER),
    }
}

#[tokio::test]
async fn fresh_catalog_survives_reopen_without_contacting_the_gateway() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("https://{}/v1", listener.local_addr().unwrap());
    // This listener cannot serve HTTPS. A fresh cache must let preparation finish anyway.
    let first = discovery(directory.path(), &base_url, "seed-key", &[]);
    let expected = CatalogSnapshot {
        models: vec![CACHED.into(), MANUAL.into()],
        fetched_at: OffsetDateTime::now_utc() - Duration::minutes(5),
    };
    first.save_cache(&expected).await;
    drop(first);

    let second = discovery(directory.path(), &base_url, "seed-key", &[MANUAL]);
    let (restored, registration) =
        tokio::time::timeout(std::time::Duration::from_secs(2), second.prepare())
            .await
            .expect("cache hit should finish before the upstream timeout")
            .unwrap();
    let restored = restored.unwrap();
    assert_eq!(restored.models, expected.models);
    assert_eq!(restored.fetched_at, expected.fetched_at);
    assert_eq!(registration.info.models, [CACHED, DEFAULT, MANUAL]);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );

    let rotated = discovery(directory.path(), &base_url, "rotated-key", &[]);
    assert!(rotated.read_cache().await.is_none());
}

#[tokio::test]
async fn cold_gateway_failure_registers_only_manual_models_without_caching_them() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("https://{}/v1", listener.local_addr().unwrap());
    let unavailable = tokio::spawn(async move {
        // Close the connection before TLS can complete.
        drop(listener.accept().await.unwrap());
    });
    let fetcher = discovery(directory.path(), &base_url, "seed-key", &[MANUAL, DEFAULT]);
    let (snapshot, registration) =
        tokio::time::timeout(std::time::Duration::from_secs(2), fetcher.prepare())
            .await
            .unwrap()
            .unwrap();
    unavailable.await.unwrap();

    assert!(snapshot.is_none());
    assert_eq!(registration.info.default_model, DEFAULT);
    assert_eq!(registration.info.models, [DEFAULT, MANUAL]);
    assert!(registration.adapters.contains_key(MANUAL));
    assert!(fetcher.cache.load(&fetcher.cache_key).unwrap().is_none());
}

#[tokio::test]
async fn expired_and_future_catalogs_are_cache_misses() {
    let directory = tempfile::tempdir().unwrap();
    let first = discovery(directory.path(), "https://127.0.0.1:1/v1", "seed-key", &[]);
    for fetched_at in [
        OffsetDateTime::now_utc() - CACHE_TTL,
        OffsetDateTime::now_utc() + Duration::hours(1),
    ] {
        first
            .save_cache(&CatalogSnapshot {
                models: vec![DEFAULT.into()],
                fetched_at,
            })
            .await;
        assert!(first.read_cache().await.is_none());
    }
}

#[test]
fn legacy_catalog_is_read_for_the_matching_key_and_keeps_its_timestamp() {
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
    let legacy = read_legacy_cache(&path, &key).unwrap();
    assert_eq!(legacy.models, [DEFAULT, CACHED]);
    assert_eq!(
        legacy.fetched_at.unix_timestamp_nanos(),
        i128::from(timestamp) * 1_000_000
    );
    assert!(read_legacy_cache(&path, "another-provider").is_none());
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
                    provider_id: PROVIDER.into(),
                    model_id: DEFAULT.into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let custom = context
        .spawn(
            PreparedPlugin::prepare(CustomModelPlugin, fetcher.registration(&[]).unwrap().into())
                .unwrap(),
        )
        .await
        .unwrap();
    let service = context
        .reflect()
        .get::<CustomModels>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let llm = context
        .reflect()
        .get::<LlmRuntime>(cordis_plugin_sdk::ServiceVisibility::Published)
        .unwrap()
        .unwrap();
    let active = ActiveModelDiscovery::new(
        Arc::new(fetcher),
        Some(CatalogSnapshot {
            models: vec![],
            fetched_at: OffsetDateTime::now_utc() - CACHE_TTL,
        }),
    );
    let publish = |registration| service.update_catalog(registration, 0);
    tokio::join!(active.refresh_if_expired(publish), async {
        gateway.started.notified().await;
        tokio::time::timeout(Wait::from_millis(200), active.refresh_if_expired(publish))
            .await
            .expect("a second reader should not wait for the gateway");
        assert_eq!(llm.providers()[0].models, [DEFAULT, MANUAL]);
        gateway.respond.notify_one();
    });
    active.refresh_if_expired(publish).await;
    assert_eq!(gateway.calls.load(Ordering::Relaxed), 1);
    assert_eq!(llm.providers()[0].models, [DEFAULT, MANUAL]);

    active.current.lock().await.retry_at = Some(tokio::time::Instant::now());
    active.refresh_if_expired(publish).await;
    assert_eq!(gateway.calls.load(Ordering::Relaxed), 2);
    assert_eq!(llm.providers()[0].models, [CACHED, DEFAULT, MANUAL]);
    custom.dispose().await.unwrap();
    catalog.dispose().await.unwrap();
}
