//! 运行时拥有模型路由代次，内核端口和直接调用共用一次性准备链路。

use core_contracts::{
    CallContext, ErrorCategory, KernelModelProvider, KernelModelRequest, ModelAction, ModelAdapter,
    ModelAdapterIdentity, ModelChunk, ModelChunkStream, ModelProviderInfo, ModelRef, ModelReply,
    ModelSelectionCatalog, ModelSelectionError, ModelUsage, TextProviderIdentity, TransientUpdate,
};
use core_services::base::{AdapterHandle, LlmRuntime};
use futures_util::{StreamExt, stream};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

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
                text: "hello".into(),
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
        provider_id: "fixture".into(),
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

#[test]
fn kernel_bridge_and_direct_prepared_call_share_the_adapter_result_and_usage() {
    run(async {
        let runtime = LlmRuntime::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let _handle = runtime
            .register_adapter(provider(), adapters(1, &dispatches))
            .unwrap();
        let mut prepared = runtime.prepare_call(&model()).unwrap();
        let mut context = context();
        let emitted = Arc::new(Mutex::new(String::new()));
        context.set_transient_sink({
            let emitted = emitted.clone();
            move |update| {
                if let TransientUpdate::Token(text) = update {
                    emitted.lock().unwrap().push_str(text);
                }
            }
        });

        let reply = prepared.complete(request(), context.clone()).await.unwrap();
        assert_eq!(reply.usage, USAGE);
        assert!(matches!(reply.action, ModelAction::Final(text) if text == "hello"));
        assert_eq!(
            prepared
                .complete(request(), context.clone())
                .await
                .unwrap_err()
                .category,
            ErrorCategory::Conflict
        );
        assert_eq!(dispatches.load(Ordering::Relaxed), 1);

        let resolved = runtime.resolve(&model()).unwrap();
        let reply = resolved
            .complete_measured(request(), context)
            .await
            .unwrap();
        assert_eq!(reply.usage, USAGE);
        assert_eq!(dispatches.load(Ordering::Relaxed), 2);
        assert_eq!(emitted.lock().unwrap().as_str(), "hellohello");
    });
}

#[test]
fn discovery_update_keeps_prepared_calls_and_adds_new_models() {
    run(async {
        let runtime = LlmRuntime::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let handle = runtime
            .register_adapter(provider(), adapters(1, &dispatches))
            .unwrap();
        let mut prepared = runtime.prepare_call(&model()).unwrap();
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
        assert!(prepared.complete(request(), context()).await.is_ok());
        assert_eq!(dispatches.load(Ordering::Relaxed), 1);
        assert_eq!(
            handle.update_catalog(provider(), adapters(2, &dispatches)),
            Err(ErrorCategory::Conflict)
        );
        assert!(runtime.resolve(&alternate).is_some());
    });
}

#[test]
fn replacement_retires_old_unpolled_calls_and_keeps_started_streams() {
    run(async {
        let runtime = LlmRuntime::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let mut handle = runtime
            .register_adapter(provider(), adapters(1, &dispatches))
            .unwrap();
        let old_provider = runtime.resolve(&model()).unwrap();
        let mut prepared = runtime.prepare_call(&model()).unwrap();
        let mut pending = prepared.stream(request(), context()).unwrap();
        let mut prepared_started = runtime.prepare_call(&model()).unwrap();
        let mut started = prepared_started.stream(request(), context()).unwrap();
        assert!(matches!(
            started.next().await,
            Some(ModelChunk::TextDelta { .. })
        ));

        handle
            .replace(provider(), adapters(2, &dispatches))
            .unwrap();
        assert!(
            matches!(pending.next().await, Some(ModelChunk::Finish(Err(failure))) if failure.category == ErrorCategory::Unavailable)
        );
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
        let runtime = LlmRuntime::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let _handle = runtime
            .register_adapter(provider(), adapters(1, &dispatches))
            .unwrap();
        let mut prepared = runtime.prepare_call(&model()).unwrap();
        let context = context();
        let cancellation = context.cancellation_token.clone();
        let mut pending = prepared.stream(request(), context).unwrap();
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
        let runtime = LlmRuntime::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let mut handle = runtime
            .register_adapter(provider(), adapters(1, &dispatches))
            .unwrap();
        let mut pending = runtime.prepare_call(&model()).unwrap();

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
            pending
                .complete(request(), context())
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
    let runtime = LlmRuntime::new(model(), vec![], BTreeMap::new());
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
    let runtime = LlmRuntime::new(model(), vec![], BTreeMap::new());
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
    runtime: &LlmRuntime,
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
        let runtime = LlmRuntime::new(model(), vec![], BTreeMap::new());
        let dispatches = Arc::new(AtomicUsize::new(0));
        let (handle, extra) = register_extra_model(&runtime, &dispatches, None);
        let stale = runtime.resolve(&extra).unwrap();
        let mut prepared = runtime.prepare_call(&extra).unwrap();
        handle
            .update_catalog(provider(), adapters(1, &dispatches))
            .unwrap();

        assert!(runtime.resolve(&extra).is_none());
        assert!(!stale.is_active());
        assert_eq!(
            stale
                .complete_measured(request(), context())
                .await
                .unwrap_err()
                .category,
            ErrorCategory::Unavailable
        );
        assert_eq!(
            prepared.complete(request(), context()).await.unwrap().usage,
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
    let runtime = LlmRuntime::new(model(), vec![], BTreeMap::new());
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
    let runtime = LlmRuntime::new(model(), vec![], BTreeMap::new());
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
