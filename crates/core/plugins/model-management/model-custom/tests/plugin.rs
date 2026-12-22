use codeagent_plugin_model_custom::{
    CustomModelConfig, CustomModelPlugin, CustomModels, Factory, ProviderRegistration,
};
use cordis_plugin_sdk::{Context, FiberState, PreparedPlugin, Runtime, Service};
use core_contracts::ModelRef;
use core_contracts::{
    CallContext, ErrorCategory, KernelModelRequest, ModelAction, ModelAdapter,
    ModelAdapterIdentity, ModelChunk, ModelChunkStream, ModelProviderInfo, ModelReply,
    TextProviderIdentity,
};
use futures_util::StreamExt;
use model_access_contracts::services::LlmRuntime;
use std::{
    env, io,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::runtime::{Builder, Handle};

const TEST_PROCESS: &str = "CODEAGENT_MODEL_CUSTOM_FIXTURE_PROCESS";
const FIXTURE_KEY: &str = "fixture-volcano";
const DEFAULT_MODEL: &str = "deepseek-test";
const SECOND_MODEL: &str = "zhipu/GLM-test";

#[test]
fn custom_models_follow_runtime_lifecycle() {
    // 子进程启动时注入合成凭据，避免并发测试修改全局环境变量。
    if env::var(TEST_PROCESS).ok().as_deref() != Some("child") {
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "custom_models_follow_runtime_lifecycle",
                "--nocapture",
            ])
            .env(TEST_PROCESS, "child")
            .env("VOLCANO_API_KEY", FIXTURE_KEY)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    }

    Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(verify_lifecycle());
}

async fn verify_lifecycle() {
    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let config = load_config();
    let default = config.default_model().clone();
    let glm = ModelRef {
        provider_id: Some("volcano".into()),
        model_id: SECOND_MODEL.into(),
    };
    {
        let connection = config.connection().unwrap();
        assert_eq!(connection.base_url, "https://gateway.example.invalid/v1");
        assert!(
            connection.bearer() == FIXTURE_KEY,
            "wrong gateway credential"
        );
    }

    let custom = Factory
        .activate(
            &context,
            prepare_fixture(config, [DEFAULT_MODEL, SECOND_MODEL]).unwrap(),
        )
        .await
        .unwrap();
    let pending = custom.state();
    assert_eq!(pending.state, FiberState::Pending);
    assert_eq!(pending.missing_dependencies, [LlmRuntime::NAME]);
    assert!(context.get::<CustomModels>().is_err());

    let owner = codeagent_plugin_cac_llm::Factory
        .activate(&context, default.clone())
        .await
        .unwrap();
    assert_eq!(custom.ready().await.unwrap().state, FiberState::Active);
    assert!(context.get::<CustomModels>().is_ok());
    use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, PluginRunContext};
    use model_access_contracts::events::ThinkingChangedEvent;
    use model_access_contracts::services::ThinkingNotifications;
    use model_providers_contracts::events::ProviderAccountAddedEvent;
    use model_providers_contracts::services::{ProviderAccountNotifications, ProviderAccounts};
    let (send, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let _subscriber = context
        .inject(
            "test.model-settings",
            InjectSpec::none(),
            move |plugin: PluginRunContext| {
                let accounts = send.clone();
                let thinking = send.clone();
                plugin
                    .on(
                        Listener::<ProviderAccountAddedEvent>::sync(move |_, event| {
                            accounts.send(event.properties.account_id.clone()).unwrap();
                            Ok(())
                        })
                        .options(ListenerOptions::global()),
                    )
                    .unwrap();
                plugin
                    .on(Listener::<ThinkingChangedEvent>::sync(move |_, event| {
                        thinking.send(event.session_id.clone().unwrap()).unwrap();
                        Ok(())
                    })
                    .options(ListenerOptions::global()))
                    .unwrap();
                async { Ok::<_, std::io::Error>(()) }
            },
        )
        .await
        .unwrap();
    context
        .get::<ProviderAccountNotifications>()
        .unwrap()
        .call(|notices, _| {
            let saved = ProviderAccounts {
                bindings: [("account".into(), Some(2))].into(),
                active: None,
            };
            (notices.0)("volcano", &ProviderAccounts::default(), &saved);
        })
        .unwrap();
    context
        .get::<ThinkingNotifications>()
        .unwrap()
        .call(|notices, _| {
            (notices.0)(&"session".into(), false, true);
        })
        .unwrap();
    assert_eq!(seen.try_recv().unwrap(), "account");
    assert_eq!(seen.try_recv().unwrap(), "session");
    let models = context.get::<LlmRuntime>().unwrap();
    assert_eq!(
        models
            .call(|models, _| models.default_model().clone())
            .unwrap(),
        default
    );
    let [provider]: [ModelProviderInfo; 1] = models
        .call(|models, _| models.providers())
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(provider.id, "volcano");
    assert_eq!(provider.models, [DEFAULT_MODEL, SECOND_MODEL]);

    let request = || KernelModelRequest {
        messages: &[],
        remaining_tokens: 64,
        remaining_cost_micros: 100,
    };
    let call = CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "owner".into(),
    );
    for model in [&default, &glm] {
        let mut prepared = models
            .call(|models, _| models.bind_model(model))
            .unwrap()
            .unwrap();
        let chunks: Vec<_> = prepared
            .dispatch_chunks(request(), call.clone())
            .unwrap()
            .collect()
            .await;
        assert!(matches!(
            chunks.as_slice(),
            [
                ModelChunk::TextDelta { text, .. },
                ModelChunk::Finish(Ok(reply)),
            ] if text == &model.model_id
                && matches!(&reply.action, ModelAction::Final(text) if text == &model.model_id)
        ));
    }

    let mut prepared = models
        .call(|models, _| models.bind_model(&glm))
        .unwrap()
        .unwrap();
    assert!(custom.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(
        models
            .call(|models, _| models.providers().is_empty())
            .unwrap()
    );
    assert!(context.get::<CustomModels>().is_err());
    assert!(matches!(
        prepared.dispatch_chunks(request(), call),
        Err(ErrorCategory::Unavailable)
    ));

    verify_registration_conflict(&context, &models, glm).await;
    owner.dispose().await.unwrap();
}

async fn verify_registration_conflict(
    context: &Context,
    models: &cordis_plugin_sdk::ServiceRef<LlmRuntime>,
    glm: ModelRef,
) {
    let occupied = ModelProviderInfo {
        id: glm.provider_id.unwrap(),
        name: "Occupied".into(),
        models: vec![glm.model_id.clone()],
        default_model: glm.model_id.clone(),
    };
    let adapter: Arc<dyn ModelAdapter> = Arc::new(OccupiedRoute);
    let reservation = models
        .call(|models, _| {
            models.register_adapter(occupied.clone(), [(glm.model_id, adapter)].into())
        })
        .unwrap()
        .unwrap();
    // 已有同名网关时保持原目录，避免半挂载的代次替换。
    let failed = context
        .spawn(
            PreparedPlugin::prepare(
                CustomModelPlugin,
                prepare_fixture(load_config(), [DEFAULT_MODEL, SECOND_MODEL])
                    .unwrap()
                    .into(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let state = failed.state();
    assert_eq!(state.state, FiberState::Failed);
    let failure = state.failure.unwrap();
    assert!(
        failure
            .cause
            .to_string()
            .contains(ErrorCategory::Conflict.code()),
        "{:?}",
        failure.cause,
    );
    assert_eq!(
        models.call(|models, _| models.providers()).unwrap(),
        [occupied]
    );
    assert!(context.get::<CustomModels>().is_err());
    failed.dispose().await.unwrap();
    drop(reservation);
    assert!(
        models
            .call(|models, _| models.providers().is_empty())
            .unwrap()
    );
}

fn load_config() -> CustomModelConfig {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/providers.json");
    CustomModelConfig::load(&path).unwrap()
}

fn prepare_fixture(
    config: CustomModelConfig,
    discovered_models: impl IntoIterator<Item = &'static str>,
) -> io::Result<ProviderRegistration> {
    config.prepare(
        discovered_models
            .into_iter()
            .map(|model| {
                (
                    model.into(),
                    Arc::new(FixtureProvider(model.into())) as Arc<dyn ModelAdapter>,
                )
            })
            .collect(),
    )
}

#[test]
fn registration_requires_a_default_model_adapter() {
    let error = prepare_fixture(load_config(), [SECOND_MODEL])
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(
        error
            .to_string()
            .contains("default model adapter is missing")
    );
}

struct FixtureProvider(String);

impl ModelAdapter for FixtureProvider {
    fn identity(&self) -> ModelAdapterIdentity {
        ModelAdapterIdentity {
            approval: Some(fixture_identity()),
            ..Default::default()
        }
    }

    fn stream<'a>(
        &'a self,
        _request: KernelModelRequest<'a>,
        _context: CallContext,
    ) -> ModelChunkStream<'a> {
        Box::pin(futures_util::stream::iter([
            ModelChunk::TextDelta {
                block_index: 0,
                text: self.0.clone(),
            },
            ModelChunk::Finish(Ok(ModelReply {
                action: ModelAction::Final(self.0.clone()),
                usage: Default::default(),
            })),
        ]))
    }
}

struct OccupiedRoute;

impl ModelAdapter for OccupiedRoute {
    fn identity(&self) -> ModelAdapterIdentity {
        ModelAdapterIdentity {
            approval: Some(fixture_identity()),
            ..Default::default()
        }
    }

    fn stream<'a>(
        &'a self,
        _request: KernelModelRequest<'a>,
        _context: CallContext,
    ) -> ModelChunkStream<'a> {
        unreachable!("reserved route is only used to force a registration conflict")
    }
}

fn fixture_identity() -> TextProviderIdentity {
    TextProviderIdentity {
        plugin_id: "fixture.provider".into(),
        plugin_version: "1".into(),
        config_digest: [0; 32],
    }
}

#[test]
fn settings_id_is_rechecked_when_scoped_routes_change() {
    use codeagent_plugin_model_custom::{ProviderManagement, ProviderManagementPolicy};
    use core_contracts::ModelRouteScope;
    Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let runtime = Runtime::new(Handle::current());
            let context = runtime.context();
            let expected = ModelRef {
                provider_id: Some("late".into()),
                model_id: "family/model".into(),
            };
            let owner = codeagent_plugin_cac_llm::Factory
                .activate(&context, expected.clone())
                .await
                .unwrap();
            let settings = ProviderManagement::new(
                serde_json::from_value(serde_json::json!({"model":"family/model"})).unwrap(),
                ProviderManagementPolicy {
                    valid_base_url: |_| true,
                    has_environment_credential: |_| false,
                    profile_available: |_| true,
                },
            )
            .unwrap();
            let route = || {
                let info = ModelProviderInfo {
                    id: "late".into(),
                    name: "Late".into(),
                    models: vec![expected.model_id.clone()],
                    default_model: expected.model_id.clone(),
                };
                let adapter =
                    Arc::new(FixtureProvider(expected.model_id.clone())) as Arc<dyn ModelAdapter>;
                (info, [(expected.model_id.clone(), adapter)].into())
            };
            context
                .get::<LlmRuntime>()
                .unwrap()
                .call(|catalog, _| {
                    let resolve = |scope| settings.settings_default(catalog, scope).unwrap();
                    let scope = ModelRouteScope::new("owner", Some("workspace".into()));
                    let other = ModelRouteScope::new("other", Some("workspace".into()));
                    let sibling = ModelRouteScope::new("owner", Some("sibling".into()));
                    assert_eq!(resolve(Some(&scope)), None);
                    let handle = catalog
                        .register_scoped_adapters(&scope, vec![route()], vec![])
                        .unwrap();
                    assert_eq!(resolve(Some(&scope)).as_ref(), Some(&expected));
                    assert_eq!(resolve(None), None);
                    assert_eq!(resolve(Some(&other)), None);
                    assert_eq!(resolve(Some(&sibling)), None);
                    drop(handle);
                    assert_eq!(resolve(Some(&scope)), None);
                    let (info, adapters) = route();
                    let _global = catalog.register_adapter(info, adapters).unwrap();
                    assert_eq!(resolve(None).as_ref(), Some(&expected));
                    assert_eq!(resolve(Some(&other)).as_ref(), Some(&expected));
                })
                .unwrap();
            owner.dispose().await.unwrap();
        });
}

#[tokio::test]
async fn project_snapshot_and_another_catalog_share_one_workspace() {
    use codeagent_plugin_cac_llm::HttpsModelGateway;
    use codeagent_plugin_model_custom::ProjectModelSnapshots;
    use core_contracts::ModelRouteScope;

    let runtime = Runtime::new(Handle::current());
    let context = runtime.context();
    let peer = ModelRef {
        provider_id: Some("peer".into()),
        model_id: "peer-model".into(),
    };
    let owner = codeagent_plugin_cac_llm::Factory
        .activate(&context, peer.clone())
        .await
        .unwrap();
    let scope = ModelRouteScope::new("owner", Some("workspace".into()));
    let service = context.get::<LlmRuntime>().unwrap();
    service
        .call(|catalog, _| {
            let info = ModelProviderInfo {
                id: "peer".into(),
                name: "Peer".into(),
                models: vec![peer.model_id.clone()],
                default_model: peer.model_id.clone(),
            };
            let adapter = Arc::new(FixtureProvider(peer.model_id.clone())) as Arc<dyn ModelAdapter>;
            let routes = [(peer.model_id.clone(), adapter)].into();
            let _peer = catalog
                .register_scoped_adapters(&scope, vec![(info, routes)], vec![])
                .unwrap();

            let snapshots = ProjectModelSnapshots::new(
                None,
                |_, url, key, _| Ok(Arc::new(HttpsModelGateway::new(url, key)?)),
                |_| unreachable!("fixture uses a plaintext key"),
                |profile| profile == "openai-chat",
            );
            let load = |id: &str| {
                let document = serde_json::from_value(serde_json::json!({
                    "enterprise": { "providers": { (id): {
                        "apiBaseUrl": "https://gateway.example/v1",
                        "apiKey": "fixture",
                        "mainModel": "local-model"
                    }}}
                }))
                .unwrap();
                snapshots.load(
                    catalog,
                    &scope,
                    || Ok(Some(document)),
                    |_, publish| publish(),
                )
            };
            let local = |id: &str| ModelRef {
                provider_id: Some(id.into()),
                model_id: "local-model".into(),
            };
            load("local").unwrap();
            assert_eq!(catalog.providers_for(&scope).len(), 2);
            assert!(catalog.bind_model_for(&scope, &local("local")).is_ok());

            assert_eq!(
                load("peer").unwrap_err().to_string(),
                ErrorCategory::Conflict.code()
            );
            assert!(catalog.bind_model_for(&scope, &local("local")).is_ok());
            load("renamed").unwrap();
            assert!(catalog.bind_model_for(&scope, &local("local")).is_err());
            assert!(catalog.bind_model_for(&scope, &local("renamed")).is_ok());
            assert!(catalog.bind_model_for(&scope, &peer).is_ok());

            drop(snapshots);
            assert_eq!(catalog.providers_for(&scope).len(), 1);
            assert!(catalog.bind_model_for(&scope, &peer).is_ok());
        })
        .unwrap();
    owner.dispose().await.unwrap();
}
