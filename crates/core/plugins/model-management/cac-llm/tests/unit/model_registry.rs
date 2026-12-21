use super::ModelRegistry;
// 运行时拥有模型路由代次，内核端口和直接调用共用一次性准备链路。

use core_contracts::{
    CallContext, ErrorCategory, KernelModelProvider, KernelModelRequest, ModelAction, ModelAdapter,
    ModelAdapterIdentity, ModelChunk, ModelChunkStream, ModelFailure, ModelFailureDetail,
    ModelProviderInfo, ModelRef, ModelReply, ModelRouteScope, ModelUsage, TextProviderIdentity,
    TransientUpdate,
};
use futures_util::{StreamExt, stream};
use model_access_contracts::{
    ModelSelectionCatalog, ModelSelectionError,
    services::{AdapterHandle, BoundModelRoute, ModelRuntimeBackend},
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

#[path = "model_registry/scoped.rs"]
mod scoped;

const USAGE: ModelUsage = ModelUsage {
    input_tokens: 2,
    output_tokens: 1,
    cached_input_tokens: 0,
    cost_micros: 0,
};

struct Fixture {
    config: u8,
    _registration: Option<AdapterHandle>,
    readiness: Option<Box<dyn Fn() + Send + Sync>>,
    dispatches: Arc<AtomicUsize>,
}

impl ModelAdapter for Fixture {
    fn publication_revision(&self) -> Option<[u8; 32]> {
        Some([self.config; 32])
    }

    fn is_active(&self) -> bool {
        if let Some(readiness) = &self.readiness {
            readiness();
        }
        true
    }

    fn identity(&self) -> ModelAdapterIdentity {
        let identity = TextProviderIdentity {
            plugin_id: "model-fixture".into(),
            plugin_version: "1".into(),
            config_digest: [self.config; 32],
        };
        ModelAdapterIdentity {
            text: Some(identity.clone()),
            approval: Some(identity),
            pins_dispatch_configuration: true,
        }
    }

    fn stream<'a>(
        &'a self,
        _request: KernelModelRequest<'a>,
        _context: CallContext,
    ) -> ModelChunkStream<'a> {
        self.dispatches.fetch_add(1, Ordering::Relaxed);
        Box::pin(stream::iter([
            ModelChunk::TextDelta {
                block_index: 0,
                text: "he".into(),
            },
            ModelChunk::TextDelta {
                block_index: 0,
                text: "llo".into(),
            },
            ModelChunk::Finish(Ok(ModelReply {
                action: ModelAction::Final("hello".into()),
                usage: USAGE,
            })),
        ]))
    }
}

fn model() -> ModelRef {
    ModelRef {
        provider_id: Some("fixture".into()),
        model_id: "model".into(),
    }
}

fn provider() -> ModelProviderInfo {
    ModelProviderInfo {
        id: "fixture".into(),
        name: "Fixture".into(),
        models: vec!["model".into()],
        default_model: "model".into(),
    }
}

fn adapters(config: u8, dispatches: &Arc<AtomicUsize>) -> BTreeMap<String, Arc<dyn ModelAdapter>> {
    let implementation: Arc<dyn ModelAdapter> = Arc::new(Fixture {
        config,
        _registration: None,
        readiness: None,
        dispatches: dispatches.clone(),
    });
    [("model".into(), implementation)].into()
}

fn request() -> KernelModelRequest<'static> {
    KernelModelRequest {
        messages: &[],
        remaining_tokens: 3,
        remaining_cost_micros: 0,
    }
}

struct RoleFixture {
    adapter: Arc<dyn ModelAdapter>,
    roles: Vec<core_contracts::ModelRole>,
}

impl ModelAdapter for RoleFixture {
    fn identity(&self) -> ModelAdapterIdentity {
        self.adapter.identity()
    }

    fn model_roles(&self) -> &[core_contracts::ModelRole] {
        &self.roles
    }

    fn stream<'a>(
        &'a self,
        request: KernelModelRequest<'a>,
        context: CallContext,
    ) -> ModelChunkStream<'a> {
        self.adapter.stream(request, context)
    }
}

#[test]
fn role_resolution_respects_scope_and_prefers_the_sessions_provider() {
    use core_contracts::ModelRole::{Classifier, Deep, Main, Small, Vl};

    let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
    let dispatches = Arc::new(AtomicUsize::new(0));
    let fixture = adapters(1, &dispatches).remove("model").unwrap();
    let role_adapter = |roles| {
        Arc::new(RoleFixture {
            adapter: fixture.clone(),
            roles,
        }) as Arc<dyn ModelAdapter>
    };
    let provider_registration = |id: &str, roles: Vec<core_contracts::ModelRole>| {
        let main = format!("{id}-main");
        let alternate = format!("{id}-alternate");
        (
            ModelProviderInfo {
                id: id.into(),
                name: id.into(),
                models: vec![main.clone(), alternate.clone()],
                default_model: main.clone(),
            },
            [
                (main, role_adapter(vec![Main])),
                (alternate, role_adapter(roles)),
            ]
            .into(),
        )
    };
    let scope = ModelRouteScope::new("operator", Some("project".into()));
    let foreign = ModelRouteScope::new("other-operator", Some("other-project".into()));
    let _handle = runtime
        .register_scoped_adapters(
            &scope,
            vec![
                provider_registration("first", vec![Small]),
                provider_registration("second", vec![Small, Deep]),
                provider_registration("third", vec![]),
            ],
            vec![],
        )
        .unwrap();
    let target = |role| {
        runtime
            .role_model(Some(&scope), Some("second"), role)
            .unwrap()
    };
    assert_eq!(target(Small).model_id, "second-alternate");
    assert!(
        runtime
            .role_model(Some(&scope), Some("third"), Small)
            .is_none()
    );
    assert_eq!(
        runtime
            .role_model(Some(&scope), None, Small)
            .unwrap()
            .model_id,
        "first-alternate"
    );
    assert_eq!(target(Deep).model_id, "second-alternate");
    assert_eq!(target(Vl).model_id, "second-main");
    assert!(runtime.role_model(Some(&scope), None, Classifier).is_none());
    assert!(runtime.role_model(Some(&foreign), None, Small).is_none());
}

fn context() -> CallContext {
    CallContext::new(
        "request".into(),
        "trace".into(),
        Instant::now() + Duration::from_secs(10),
        "owner".into(),
    )
}

fn run(test: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(test);
}

async fn collect_bound(
    route: &mut BoundModelRoute,
    request: KernelModelRequest<'_>,
    context: CallContext,
) -> Result<ModelReply, ModelFailure> {
    let mut chunks = route.dispatch_chunks(request, context.clone())?;
    while let Some(chunk) = chunks.next().await {
        match chunk {
            ModelChunk::Finish(result) => return result,
            ModelChunk::TextDelta { text, .. } => context.emit_token(&text),
            _ => {}
        }
    }
    panic!("fixture stream ended without a terminal chunk");
}

#[test]
fn scope_overlays_whole_providers_and_does_not_reuse_another_workspace_identity() {
    run(async {
        let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
        let sends = Arc::new(AtomicUsize::new(0));
        let configuration = || vec![(provider(), adapters(1, &sends))];
        let _global = runtime
            .register_adapter(provider(), adapters(1, &sends))
            .unwrap();
        let first = ModelRouteScope::new("owner", Some("first".to_owned()));
        let second = ModelRouteScope::new("owner", Some("second".to_owned()));
        let foreign = ModelRouteScope::new("another-owner", Some("first".to_owned()));
        let mut prepared_fallback = runtime.bind_model_for(&first, &model()).unwrap();
        let mut waiting = prepared_fallback
            .dispatch_chunks(request(), context())
            .unwrap();
        let first_handle = runtime
            .register_scoped_adapters(&first, configuration(), vec![])
            .unwrap();
        let _second = runtime
            .register_scoped_adapters(&second, configuration(), vec![])
            .unwrap();
        assert!(matches!(
            waiting.next().await,
            Some(ModelChunk::Finish(Err(failure))) if failure.category == ErrorCategory::Unavailable
        ));
        assert_eq!(sends.load(Ordering::Relaxed), 0);
        let first_identity = runtime
            .resolve_for(&first, &model())
            .unwrap()
            .approval_provider_identity()
            .unwrap();
        let second_identity = runtime
            .resolve_for(&second, &model())
            .unwrap()
            .approval_provider_identity()
            .unwrap();
        let foreign_identity = runtime
            .resolve_for(&foreign, &model())
            .unwrap()
            .approval_provider_identity()
            .unwrap();
        assert_ne!(first_identity.config_digest, second_identity.config_digest);
        assert_eq!(foreign_identity.config_digest, [1; 32]);
        assert_eq!(
            runtime.with_pinned_model(Some(&first), &model(), &second_identity, || true),
            None
        );
        assert_eq!(
            runtime.with_pinned_model(Some(&first), &model(), &first_identity, || true),
            Some(true)
        );
        assert!(
            runtime
                .resolve_unique_approval_identity_for(&first, &second_identity)
                .is_none()
        );

        let invalid = vec![(provider(), BTreeMap::new())];
        assert_eq!(
            first_handle.replace(invalid, vec![]),
            Err(ErrorCategory::Validation)
        );
        assert!(runtime.resolve_for(&first, &model()).is_some());
        first_handle
            .replace(vec![], vec![model().provider_id.clone().unwrap()])
            .unwrap();
        assert!(runtime.providers_for(&first).is_empty());
        assert!(runtime.resolve_for(&first, &model()).is_none());
        assert!(runtime.resolve_for(&second, &model()).is_some());

        drop(first_handle);
        assert_eq!(runtime.providers_for(&first), vec![provider()]);
        assert!(runtime.resolve_for(&first, &model()).is_some());
    });
}

#[test]
fn batched_publication_rejects_partial_conflicts_and_keeps_legacy_out_of_candidates() {
    let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
    let sends = Arc::new(AtomicUsize::new(0));
    let _published = runtime
        .register_adapter(provider(), adapters(1, &sends))
        .unwrap();
    let legacy = ModelProviderInfo {
        id: "legacy".into(),
        ..provider()
    };
    let legacy_model = ModelRef {
        provider_id: Some(legacy.id.clone()),
        ..model()
    };
    let conflict = vec![
        (legacy.clone(), adapters(2, &sends)),
        (provider(), adapters(1, &sends)),
    ];
    assert!(matches!(
        runtime.register_adapters(conflict, &[]),
        Err(ErrorCategory::Conflict)
    ));
    assert!(runtime.resolve(&legacy_model).is_none());

    let mut legacy_handles = runtime
        .register_adapters(
            vec![(legacy.clone(), adapters(2, &sends))],
            &[legacy_model.provider_id.clone().unwrap()],
        )
        .unwrap();
    assert!(runtime.bind_model(&legacy_model).is_ok());
    assert_eq!(runtime.providers(), vec![provider()]);

    let old = runtime.resolve(&legacy_model).unwrap();
    assert_eq!(
        runtime.replace_registered_adapters_with_default(
            &mut legacy_handles,
            vec![(provider(), adapters(3, &sends))],
            &[],
            Some(model()),
        ),
        Err(ErrorCategory::Conflict)
    );
    assert!(old.is_active());
    assert_eq!(runtime.effective_default(), Some(model()));

    let mut sorted = adapters(4, &sends);
    sorted.insert("a-first-alphabetically".into(), sorted["model"].clone());
    runtime
        .replace_registered_adapters_with_default(
            &mut legacy_handles,
            vec![(legacy, sorted)],
            &[],
            Some(legacy_model.clone()),
        )
        .unwrap();
    assert!(!old.is_active());
    assert_eq!(runtime.effective_default(), Some(legacy_model.clone()));
    assert_eq!(
        runtime.providers()[1].models,
        ["model", "a-first-alphabetically"]
    );
    let preserved = runtime.resolve(&legacy_model).unwrap();
    let mut equivalent = adapters(4, &sends);
    equivalent.insert("a-first-alphabetically".into(), equivalent["model"].clone());
    runtime
        .replace_registered_adapters_with_default(
            &mut legacy_handles,
            vec![(
                ModelProviderInfo {
                    id: legacy_model.provider_id.clone().unwrap(),
                    ..provider()
                },
                equivalent,
            )],
            &[],
            Some(legacy_model.clone()),
        )
        .unwrap();
    assert!(preserved.is_active());
    runtime
        .replace_registered_adapters_with_default(&mut legacy_handles, vec![], &[], None)
        .unwrap();
    assert!(runtime.resolve(&legacy_model).is_none());
    assert!(runtime.resolve(&model()).is_some());
    assert_eq!(runtime.effective_default(), None);
}

#[test]
fn scoped_default_allows_project_only_configuration_without_replacing_an_unavailable_deployment_default()
 {
    let missing = ModelRef {
        provider_id: Some("deployment".into()),
        model_id: "default".into(),
    };
    let runtime = ModelRegistry::new(missing, vec![], BTreeMap::new());
    let sends = Arc::new(AtomicUsize::new(0));
    let _unrelated = runtime
        .register_adapter(provider(), adapters(1, &sends))
        .unwrap();
    let local = ModelRouteScope::new("owner", None);
    let project = ModelRouteScope::new("owner", Some("project".into()));
    assert_eq!(runtime.default_for(&local), None);
    assert_eq!(runtime.default_for(&project), None);
    let _publication = runtime
        .register_scoped_adapters(&project, vec![(provider(), adapters(2, &sends))], vec![])
        .unwrap();
    assert_eq!(runtime.default_for(&project), Some(model()));
    assert_eq!(runtime.default_for(&local), None);
}

#[test]
fn kernel_bridge_and_direct_prepared_call_share_the_adapter_result_and_usage() {
    run(async {
        let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let _handle = runtime
            .register_adapter(provider(), adapters(1, &dispatches))
            .unwrap();
        let mut prepared = runtime.bind_model(&model()).unwrap();
        let mut context = context();
        let emitted = Arc::new(Mutex::new(Vec::new()));
        context.set_transient_sink({
            let emitted = emitted.clone();
            move |update| {
                if let TransientUpdate::Token(text) = update {
                    emitted.lock().unwrap().push(text.to_owned());
                }
            }
        });

        let reply = collect_bound(&mut prepared, request(), context.clone())
            .await
            .unwrap();
        assert_eq!(reply.usage, USAGE);
        assert!(matches!(reply.action, ModelAction::Final(text) if text == "hello"));
        assert_eq!(
            collect_bound(&mut prepared, request(), context.clone())
                .await
                .unwrap_err()
                .category,
            ErrorCategory::Conflict
        );
        assert_eq!(dispatches.load(Ordering::Relaxed), 1);

        let resolved = runtime.resolve(&model()).unwrap();
        let reply = resolved.complete(request(), context).await.unwrap();
        assert_eq!(reply.usage, USAGE);
        assert_eq!(dispatches.load(Ordering::Relaxed), 2);
        assert_eq!(*emitted.lock().unwrap(), ["he", "llo", "he", "llo"]);
    });
}

#[test]
fn kernel_complete_preserves_a_failed_calls_usage_and_upstream_detail() {
    struct FailingAdapter;
    impl ModelAdapter for FailingAdapter {
        fn identity(&self) -> ModelAdapterIdentity {
            ModelAdapterIdentity {
                approval: Some(TextProviderIdentity {
                    plugin_id: "failing-model-fixture".into(),
                    plugin_version: "1".into(),
                    config_digest: [1; 32],
                }),
                ..Default::default()
            }
        }

        fn stream<'a>(&'a self, _: KernelModelRequest<'a>, _: CallContext) -> ModelChunkStream<'a> {
            Box::pin(stream::iter([ModelChunk::Finish(Err(
                ModelFailure::from_detail(ModelFailureDetail::ContextWindowExceeded)
                    .with_usage(Some(USAGE))
                    .with_upstream_status(413),
            ))]))
        }
    }

    run(async {
        let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
        let adapter: Arc<dyn ModelAdapter> = Arc::new(FailingAdapter);
        let _handle = runtime
            .register_adapter(provider(), [(model().model_id, adapter)].into())
            .unwrap();
        let failure = runtime
            .resolve(&model())
            .unwrap()
            .complete(request(), context())
            .await
            .unwrap_err();
        assert_eq!(failure.usage, Some(USAGE));
        assert_eq!(failure.public_code(), "context_window_exceeded");
        assert_eq!(failure.upstream_status(), Some(413));
    });
}

#[test]
fn discovery_update_keeps_prepared_calls_and_adds_new_models() {
    run(async {
        let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let handle = runtime
            .register_adapter(provider(), adapters(1, &dispatches))
            .unwrap();
        let mut prepared = runtime.bind_model(&model()).unwrap();
        let alternate = ModelRef {
            model_id: "another-model".into(),
            ..model()
        };
        let mut refreshed = adapters(1, &dispatches);
        refreshed.insert(
            alternate.model_id.clone(),
            refreshed[&model().model_id].clone(),
        );
        handle.update_catalog(provider(), refreshed).unwrap();

        assert!(runtime.resolve(&alternate).is_some());
        assert!(
            collect_bound(&mut prepared, request(), context())
                .await
                .is_ok()
        );
        assert_eq!(dispatches.load(Ordering::Relaxed), 1);
        assert_eq!(
            handle.update_catalog(provider(), adapters(2, &dispatches)),
            Err(ErrorCategory::Conflict)
        );
        assert!(runtime.resolve(&alternate).is_some());
    });
}

#[test]
fn scoped_discovery_preserves_prepared_calls_and_cannot_restore_overridden_routes() {
    run(async {
        let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
        let sends = Arc::new(AtomicUsize::new(0));
        let scope = ModelRouteScope::new("owner", Some("project".into()));
        let other_scope = ModelRouteScope::new("owner", Some("other".into()));
        let _deployment = runtime
            .register_adapter(provider(), adapters(1, &sends))
            .unwrap();
        let legacy = ModelProviderInfo {
            id: "legacy".into(),
            ..provider()
        };
        let handle = runtime
            .register_scoped_adapters_with_visibility(
                &scope,
                vec![
                    (provider(), adapters(2, &sends)),
                    (legacy.clone(), adapters(3, &sends)),
                ],
                vec![model().provider_id.clone().unwrap()],
                &[legacy.id.clone()],
            )
            .unwrap();
        let mut prepared = runtime.bind_model_for(&scope, &model()).unwrap();
        let extra = ModelRef {
            model_id: "discovered".into(),
            ..model()
        };
        let mut refreshed = adapters(2, &sends);
        refreshed.insert(extra.model_id.clone(), refreshed["model"].clone());
        let reordered = ModelProviderInfo {
            models: vec![extra.model_id.clone(), "model".into()],
            ..provider()
        };

        handle.update_catalog(reordered.clone(), refreshed).unwrap();
        handle.update_catalog(legacy, adapters(3, &sends)).unwrap();
        assert_eq!(runtime.providers_for(&scope), vec![reordered]);
        assert!(runtime.resolve_for(&scope, &extra).is_some());
        assert!(runtime.resolve_for(&other_scope, &extra).is_none());
        assert_eq!(
            collect_bound(&mut prepared, request(), context())
                .await
                .unwrap()
                .usage,
            USAGE
        );
        assert_eq!(
            handle.update_catalog(provider(), adapters(1, &sends)),
            Err(ErrorCategory::Conflict)
        );

        let mut delisted = runtime.bind_model_for(&scope, &extra).unwrap();
        handle
            .update_catalog(provider(), adapters(2, &sends))
            .unwrap();
        assert!(runtime.resolve_for(&scope, &extra).is_none());
        assert_eq!(
            collect_bound(&mut delisted, request(), context())
                .await
                .unwrap()
                .usage,
            USAGE
        );

        handle
            .replace(vec![], vec![model().provider_id.clone().unwrap()])
            .unwrap();
        assert_eq!(
            handle.update_catalog(provider(), adapters(2, &sends)),
            Err(ErrorCategory::Unavailable)
        );
        assert!(runtime.resolve_for(&scope, &model()).is_none());
        assert!(runtime.resolve_for(&other_scope, &model()).is_some());
    });
}

#[test]
fn replacement_retires_old_unpolled_calls_and_keeps_started_streams() {
    run(async {
        let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let mut handle = runtime
            .register_adapter(provider(), adapters(1, &dispatches))
            .unwrap();
        let old_provider = runtime.resolve(&model()).unwrap();
        let mut prepared = runtime.bind_model(&model()).unwrap();
        let mut pending = prepared.dispatch_chunks(request(), context()).unwrap();
        let mut prepared_started = runtime.bind_model(&model()).unwrap();
        let mut started = prepared_started
            .dispatch_chunks(request(), context())
            .unwrap();
        assert!(matches!(
            started.next().await,
            Some(ModelChunk::TextDelta { text, .. }) if text == "he"
        ));

        handle
            .replace(provider(), adapters(2, &dispatches))
            .unwrap();
        assert!(
            matches!(pending.next().await, Some(ModelChunk::Finish(Err(failure))) if failure.category == ErrorCategory::Unavailable)
        );
        assert!(matches!(
            started.next().await,
            Some(ModelChunk::TextDelta { text, .. }) if text == "llo"
        ));
        assert!(matches!(
            started.next().await,
            Some(ModelChunk::Finish(Ok(_)))
        ));
        assert_eq!(
            old_provider
                .approval_provider_identity()
                .unwrap()
                .config_digest,
            [1; 32]
        );
        assert!(!old_provider.is_active());
        let new_provider = runtime.resolve(&model()).unwrap();
        assert_eq!(
            new_provider
                .approval_provider_identity()
                .unwrap()
                .config_digest,
            [2; 32]
        );
        assert_eq!(runtime.providers(), vec![provider()]);
        assert_eq!(dispatches.load(Ordering::Relaxed), 1);

        drop(handle);
        assert!(runtime.providers().is_empty());
        assert!(!new_provider.is_active());
        assert!(
            runtime
                .register_adapter(provider(), adapters(3, &dispatches))
                .is_ok()
        );
    });
}

#[test]
fn cancellation_before_first_poll_never_dispatches() {
    run(async {
        let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let _handle = runtime
            .register_adapter(provider(), adapters(1, &dispatches))
            .unwrap();
        let mut prepared = runtime.bind_model(&model()).unwrap();
        let context = context();
        let cancellation = context.cancellation_token.clone();
        let mut pending = prepared.dispatch_chunks(request(), context).unwrap();
        cancellation.cancel();
        assert!(
            matches!(pending.next().await, Some(ModelChunk::Finish(Err(failure))) if failure.category == ErrorCategory::Cancelled)
        );
        assert_eq!(dispatches.load(Ordering::Relaxed), 0);
    });
}

#[test]
fn retired_runtime_rejects_registration_and_bound_calls() {
    run(async {
        let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let mut handle = runtime
            .register_adapter(provider(), adapters(1, &dispatches))
            .unwrap();
        let mut pending = runtime.bind_model(&model()).unwrap();

        runtime.retire();
        runtime.retire();
        assert!(runtime.providers().is_empty());
        assert!(runtime.resolve(&model()).is_none());
        assert_eq!(
            handle.replace(provider(), adapters(2, &dispatches)),
            Err(ErrorCategory::Unavailable)
        );
        assert!(matches!(
            runtime.register_adapter(provider(), adapters(2, &dispatches)),
            Err(ErrorCategory::Unavailable)
        ));
        assert_eq!(
            collect_bound(&mut pending, request(), context())
                .await
                .unwrap_err()
                .category,
            ErrorCategory::Unavailable
        );
        assert_eq!(dispatches.load(Ordering::Relaxed), 0);
    });
}

#[test]
fn restored_identity_requires_exactly_one_active_route() {
    let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
    let dispatches = Arc::new(AtomicUsize::new(0));
    let _handle = runtime
        .register_adapter(provider(), adapters(1, &dispatches))
        .unwrap();
    let identity = runtime
        .resolve(&model())
        .unwrap()
        .approval_provider_identity()
        .unwrap();
    assert!(
        runtime
            .resolve_unique_approval_identity(&identity)
            .is_some()
    );
    let mut different = identity.clone();
    different.config_digest = [2; 32];
    assert!(
        runtime
            .resolve_unique_approval_identity(&different)
            .is_none()
    );

    let other = ModelProviderInfo {
        id: "duplicate".into(),
        ..provider()
    };
    let duplicate = runtime
        .register_adapter(other, adapters(1, &dispatches))
        .unwrap();
    assert!(
        runtime
            .resolve_unique_approval_identity(&identity)
            .is_none()
    );
    drop(duplicate);
    assert!(
        runtime
            .resolve_unique_approval_identity(&identity)
            .is_some()
    );
}

#[test]
fn refreshing_disposes_unused_adapters_outside_the_registry_write_lock() {
    let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
    let dispatches = Arc::new(AtomicUsize::new(0));
    let handle = runtime
        .register_adapter(provider(), adapters(1, &dispatches))
        .unwrap();
    let spare = ModelProviderInfo {
        id: "spare".into(),
        ..provider()
    };
    let spare = runtime
        .register_adapter(spare, adapters(2, &dispatches))
        .unwrap();
    let discarded: Arc<dyn ModelAdapter> = Arc::new(Fixture {
        config: 1,
        _registration: Some(spare),
        readiness: None,
        dispatches,
    });
    let (done, completed) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        done.send(handle.update_catalog(provider(), [("model".into(), discarded)].into()))
            .unwrap();
    });
    completed
        .recv_timeout(Duration::from_secs(5))
        .expect("adapter drop reentered a held lock")
        .unwrap();
    worker.join().unwrap();
}

fn register_extra_model(
    runtime: &ModelRegistry,
    dispatches: &Arc<AtomicUsize>,
    readiness: Option<Box<dyn Fn() + Send + Sync>>,
) -> (AdapterHandle, ModelRef) {
    let extra = ModelRef {
        model_id: "discovered".into(),
        ..model()
    };
    let mut routes = adapters(1, dispatches);
    routes.insert(
        extra.model_id.clone(),
        Arc::new(Fixture {
            config: 2,
            _registration: None,
            readiness,
            dispatches: dispatches.clone(),
        }),
    );
    (runtime.register_adapter(provider(), routes).unwrap(), extra)
}

#[test]
fn delisting_prevents_fresh_calls_without_revoking_a_prepared_call() {
    run(async {
        let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let (handle, extra) = register_extra_model(&runtime, &dispatches, None);
        let stale = runtime.resolve(&extra).unwrap();
        let mut prepared = runtime.bind_model(&extra).unwrap();
        handle
            .update_catalog(provider(), adapters(1, &dispatches))
            .unwrap();

        assert!(runtime.resolve(&extra).is_none());
        assert!(!stale.is_active());
        assert_eq!(
            stale
                .complete(request(), context())
                .await
                .unwrap_err()
                .category,
            ErrorCategory::Unavailable
        );
        assert_eq!(
            collect_bound(&mut prepared, request(), context())
                .await
                .unwrap()
                .usage,
            USAGE
        );

        let mut routes = adapters(1, &dispatches);
        routes.insert(
            extra.model_id.clone(),
            adapters(2, &dispatches).remove("model").unwrap(),
        );
        handle.update_catalog(provider(), routes).unwrap();
        assert!(runtime.resolve(&extra).is_some());
        assert!(!stale.is_active());
        assert_eq!(dispatches.load(Ordering::Relaxed), 1);
    });
}

#[test]
fn catalog_write_rechecks_listing_after_readiness_and_skips_a_delisted_model() {
    use std::{sync::mpsc, thread};
    let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
    let dispatches = Arc::new(AtomicUsize::new(0));
    let (checking, checked) = mpsc::channel();
    let (resume, resume_at) = mpsc::channel();
    let resume_at = Mutex::new(resume_at);
    let (handle, extra) = register_extra_model(
        &runtime,
        &dispatches,
        Some(Box::new(move || {
            checking.send(()).unwrap();
            resume_at
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        })),
    );
    thread::scope(|scope| {
        let storing = scope.spawn(|| {
            runtime.commit_if_available(
                &extra,
                Box::new(|| {
                    panic!("delisted model reached the write callback");
                }),
            )
        });
        checked.recv_timeout(Duration::from_secs(5)).unwrap();
        handle
            .update_catalog(provider(), adapters(1, &dispatches))
            .unwrap();
        resume.send(()).unwrap();
        assert_eq!(
            storing.join().unwrap(),
            Err(ModelSelectionError::ModelUnavailable)
        );
    });
}

#[test]
fn catalog_refresh_waits_until_an_admitted_selection_write_has_committed() {
    use std::{sync::mpsc, thread};
    let runtime = ModelRegistry::new(model(), vec![], BTreeMap::new());
    let dispatches = Arc::new(AtomicUsize::new(0));
    let (handle, extra) = register_extra_model(&runtime, &dispatches, None);
    let (entered, writing) = mpsc::channel();
    let (resume, resume_at) = mpsc::channel();
    let (updating, at_update) = mpsc::channel();
    let (updated, after_update) = mpsc::channel();

    thread::scope(|scope| {
        let storing = scope.spawn(|| {
            runtime.commit_if_available(
                &extra,
                Box::new(move || {
                    entered.send(()).unwrap();
                    resume_at.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok(())
                }),
            )
        });
        writing.recv_timeout(Duration::from_secs(5)).unwrap();
        let refreshing = scope.spawn(move || {
            updating.send(()).unwrap();
            let result = handle.update_catalog(provider(), adapters(1, &dispatches));
            updated.send(result).unwrap();
            handle
        });
        at_update.recv_timeout(Duration::from_secs(5)).unwrap();
        let early = after_update.recv_timeout(Duration::from_millis(50));
        resume.send(()).unwrap();
        assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
        assert_eq!(storing.join().unwrap(), Ok(()));
        assert_eq!(
            after_update.recv_timeout(Duration::from_secs(5)).unwrap(),
            Ok(())
        );
        let _registration = refreshing.join().unwrap();
        assert!(runtime.resolve(&extra).is_none());
    });
}

#[tokio::test]
async fn catalog_notification_tracks_visible_changes_and_ignores_equivalent_refreshes() {
    use crate::CacLlmPlugin;
    use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Runtime};
    use model_access_contracts::services::LlmRuntime;
    use model_providers_contracts::events::{CatalogModelUpdatedEvent, CatalogUpdatedEvent};

    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    let (edits, mut edited) = tokio::sync::mpsc::unbounded_channel();
    let _listener = host
        .inject(
            "test.catalog-listener",
            InjectSpec::none(),
            move |ctx: cordis_plugin_sdk::PluginRunContext| {
                let send = send.clone();
                let edits = edits.clone();
                ctx.on(Listener::<CatalogModelUpdatedEvent>::sync(move |_, event| {
                    let _ = edits.send(event.properties.clone());
                    Ok(())
                })
                .options(ListenerOptions::global()))
                    .unwrap();
                ctx.on(Listener::<CatalogUpdatedEvent>::sync(move |_, event| {
                    let _ = send.send(event.properties.clone());
                    Ok(())
                })
                .options(ListenerOptions::global()))
                    .unwrap();
                async { Ok::<_, std::io::Error>(()) }
            },
        )
        .await
        .unwrap();
    let _catalog = host.plugin(CacLlmPlugin, model()).await.unwrap();
    let catalog = host.get::<LlmRuntime>().unwrap();
    let dispatches = Arc::new(AtomicUsize::new(0));
    let handle = catalog
        .call(|catalog, _| catalog.register_adapter(provider(), adapters(1, &dispatches)))
        .unwrap()
        .unwrap();

    let first = tokio::time::timeout(Duration::from_secs(2), receive.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.revision, 1);
    assert_eq!(first.changed_provider_ids, ["fixture"]);

    handle
        .update_catalog(provider(), adapters(1, &dispatches))
        .unwrap();
    let mut renamed = provider();
    renamed.name = "Renamed".into();
    handle
        .update_catalog(renamed, adapters(1, &dispatches))
        .unwrap();

    let second = tokio::time::timeout(Duration::from_secs(2), receive.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.revision, 2);
    assert_eq!(second.changed_provider_ids, ["fixture"]);
    let mut handles = vec![handle];
    // A deployment edit changes only the model. Preserve the provider's name.
    let mut provider = provider();
    provider.name = "Renamed".into();
    provider.models.push("extra".into());
    let mut routes = adapters(1, &dispatches);
    routes.insert("extra".into(), routes["model"].clone());
    catalog
        .call(|catalog, _| {
            catalog.replace_registered_adapters_with_default(
                &mut handles,
                vec![(provider, routes)],
                &[],
                Some(model()),
            )
        })
        .unwrap()
        .unwrap();
    let edit = tokio::time::timeout(Duration::from_secs(2), edited.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(edit.revision, 3);
    assert_eq!(edit.provider_id, "fixture");
    assert_eq!(edit.model_id, "extra");
    assert!(edit.capabilities.is_some());
    let mut remaining = self::provider();
    remaining.name = "Renamed".into();
    handles[0]
        .update_catalog(remaining, adapters(1, &dispatches))
        .unwrap();
    let removed = tokio::time::timeout(Duration::from_secs(2), edited.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(removed.revision, 4);
    assert_eq!(removed.model_id, "extra");
    assert!(removed.capabilities.is_none());
    assert!(receive.try_recv().is_err());

}

#[test]
fn single_model_change_uses_effective_capabilities_and_excludes_batch_edits() {
    use core_contracts::ModelCapabilities;
    let provider = provider();
    let mut caps = BTreeMap::from([("model".to_string(), ModelCapabilities::default())]);
    let snapshot = |caps| {
        (
            BTreeMap::from([("fixture".into(), (provider.clone(), caps))]),
            None,
        )
    };
    let before = snapshot(caps.clone());
    assert_eq!(super::single_model_change(&before, &before), None);
    caps.get_mut("model").unwrap().context_window = Some(2048);
    assert_eq!(
        super::single_model_change(&before, &snapshot(caps.clone())),
        Some(("fixture".into(), "model".into()))
    );
    caps.insert("another".into(), ModelCapabilities::default());
    assert_eq!(super::single_model_change(&before, &snapshot(caps)), None);
}
