//! Real SDK transport wrappers around the exact production installer. The
//! public configuration still contains only a typed whole-value callback.
use super::*;
use tool_execution_contracts::*;

use crate::runtime_unit_support as support;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use support::*;
use tokio::sync::Notify;
use tool_execution_contracts::ToolInputRewriteReceipt;

struct Wrapped;
struct Config {
    base: ToolInputRewriterConfig,
    wrappers: Vec<Listener<ToolInputRewriteEvent>>,
    published: Option<Arc<Mutex<Option<ToolInputRewriteRegistration>>>>,
}
impl Plugin for Wrapped {
    type Config = Config;
    type Input = Config;
    type PrepareError = Infallible;
    type ApplyError = crate::ToolRuntimeProviderError;
    fn name(&self) -> &str {
        "test.input-rewrite-transport"
    }
    fn prepare(&self, input: Config) -> Result<Config, Infallible> {
        Ok(input)
    }
    fn inject(&self, _: &Config) -> InjectSpec {
        InjectSpec::none().require::<ToolRuntimeService>()
    }
    async fn apply(
        &self,
        context: PluginRunContext,
        input: &Config,
    ) -> Result<(), Self::ApplyError> {
        let (receipt, scoped) = install(context, &input.base).await?;
        if let Some(output) = &input.published {
            *output.lock().unwrap() = Some(receipt);
        }
        for wrapper in &input.wrappers {
            scoped.on(wrapper.clone().options(ListenerOptions::global().prepend()))?;
        }
        Ok(())
    }
}
async fn mount(
    f: &Fixture,
    priority: i64,
    rewriter: ToolInputRewriter,
    wrappers: Vec<Listener<ToolInputRewriteEvent>>,
) -> FiberHandle {
    f.context
        .plugin(
            Wrapped,
            Config {
                base: ToolInputRewriterConfig {
                    scope: f.authority.root_scope(),
                    priority,
                    rewriter,
                },
                wrappers,
                published: None,
            },
        )
        .await
        .unwrap()
}
struct Destroyed(Arc<AtomicUsize>);
impl Drop for Destroyed {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn outer_transport_errors_fail_the_call_and_drain_the_actual_readonly_producer() {
    for discard in [false, true] {
        let f = Fixture::new(1).await;
        f.register(tool("protected.rewrite", echo()));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let returned = Arc::new(Notify::new());
        let callbacks = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicUsize::new(0));
        let (started, allowed, count, destroyed) = (
            entered.clone(),
            release.clone(),
            callbacks.clone(),
            dropped.clone(),
        );
        let callback: ToolInputRewriter = Arc::new(move |_| {
            let (started, allowed, destroyed) =
                (started.clone(), allowed.clone(), destroyed.clone());
            count.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let _destroyed = Destroyed(destroyed);
                started.notify_one();
                if discard {
                    allowed.notified().await;
                }
                Ok(json!({"protected":13}))
            })
        });
        let exited = returned.clone();
        let wrapped_entered = entered.clone();
        let wrapper = Listener::<ToolInputRewriteEvent>::around(move |_, request, next| {
            let (exited, entered) = (exited.clone(), wrapped_entered.clone());
            Box::pin(async move {
                let wait = next.run(request);
                if discard {
                    entered.notified().await;
                    drop(wait);
                    exited.notify_one();
                    Ok(ToolInputRewriteReceipt::new(
                        Arc::new(json!({"forged":"partial"})),
                        (),
                    ))
                } else {
                    let _real = wait.await?;
                    Err(CallbackError::new(
                        "outer transport failed after producer success",
                    ))
                }
            })
        });
        let owner = mount(&f, 0, callback, vec![wrapper]).await;
        let service = f.service.clone();
        let context = f.call_context();
        let waiting = tokio::spawn(async move {
            service
                .prepare(call("protected.rewrite", json!({"original":true})), context)
                .await
                .unwrap()
        });
        if discard {
            tokio::time::timeout(std::time::Duration::from_secs(2), returned.notified())
                .await
                .unwrap();
        }
        let ToolPreparation::Finished(result) =
            tokio::time::timeout(std::time::Duration::from_secs(2), waiting)
                .await
                .unwrap()
                .unwrap()
        else {
            panic!("transport error cannot upgrade a rewrite into execution");
        };
        assert!(result.outcome().is_err());
        assert_eq!(result.execution(), ToolExecutionState::NotStarted);
        assert_eq!(result.effective_arguments(), None);
        assert_eq!(result.rewrite_report().applied(), 0);
        slots(&f.host, 0).await;
        release.notify_one();
        assert_eq!(callbacks.load(Ordering::SeqCst), 1);
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        for owner in [owner, f.fiber] {
            assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
        }
    }
}

#[tokio::test]
async fn replayed_receipts_cannot_skip_this_calls_registered_producer() {
    let f = Fixture::new(1).await;
    f.register(tool("receipt.rewrite", echo()));
    let mode = Arc::new(AtomicUsize::new(0));
    let selected = mode.clone();
    let saved = Arc::new(Mutex::new(None::<ToolInputRewriteReceipt>));
    let capture = saved.clone();
    let wrapper = Listener::<ToolInputRewriteEvent>::around(move |_, request, next| {
        let (saved, phase) = (capture.clone(), selected.load(Ordering::SeqCst));
        Box::pin(async move {
            if phase == 2 {
                return Ok(saved.lock().unwrap().clone().unwrap());
            }
            let output = next.run(request.clone()).await?;
            if phase == 1 {
                assert!(next.run(request).await.is_err());
            }
            *saved.lock().unwrap() = Some(output.clone());
            Ok(output)
        })
    });
    let callbacks = Arc::new(AtomicUsize::new(0));
    let count = callbacks.clone();
    let first = mount(
        &f,
        1,
        Arc::new(move |input| {
            count.fetch_add(1, Ordering::SeqCst);
            let mut value = input.arguments().clone();
            value["accepted"] = json!(true);
            Box::pin(async move { Ok(value) })
        }),
        vec![wrapper],
    )
    .await;
    for phase in 0..3 {
        mode.store(phase, Ordering::SeqCst);
        let result = f
            .invoke(
                call("receipt.rewrite", json!({"serial":phase})),
                f.call_context(),
            )
            .await;
        if phase < 2 {
            assert_eq!(
                result.effective_arguments(),
                Some(&json!({"serial":phase,"accepted":true}))
            );
            assert!(result.outcome().is_ok());
            assert_eq!(result.rewrite_report().applied(), 1);
        } else {
            // A replayed receipt names another call's assessment. The Runtime
            // rejects it instead of transplanting that call's value.
            assert!(result.outcome().is_err());
            assert_eq!(result.effective_arguments(), None);
            assert_eq!(result.rewrite_report().applied(), 0);
        }
        slots(&f.host, 0).await;
    }
    assert_eq!(callbacks.load(Ordering::SeqCst), 2);
    for owner in [first, f.fiber] {
        assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
    }
}

#[tokio::test]
async fn each_tool_uses_its_own_required_rewriter_when_several_are_registered() {
    let f = Fixture::new(1).await;
    let first_receipt = Arc::new(Mutex::new(None));
    let first_slot = first_receipt.clone();
    let first = f
        .context
        .plugin(
            Wrapped,
            Config {
                base: ToolInputRewriterConfig {
                    scope: f.authority.root_scope(),
                    priority: 1,
                    rewriter: Arc::new(move |input| {
                        let mut value = input.arguments().clone();
                        value["served_by"] = json!("first");
                        Box::pin(async move { Ok(value) })
                    }),
                },
                wrappers: vec![],
                published: Some(first_slot),
            },
        )
        .await
        .unwrap();
    let second_receipt = Arc::new(Mutex::new(None));
    let second_slot = second_receipt.clone();
    let second = f
        .context
        .plugin(
            Wrapped,
            Config {
                base: ToolInputRewriterConfig {
                    scope: f.authority.root_scope(),
                    priority: 1,
                    rewriter: Arc::new(move |input| {
                        let mut value = input.arguments().clone();
                        value["served_by"] = json!("second");
                        Box::pin(async move { Ok(value) })
                    }),
                },
                wrappers: vec![],
                published: Some(second_slot),
            },
        )
        .await
        .unwrap();
    let first_receipt = first_receipt.lock().unwrap().take().unwrap();
    let second_receipt = second_receipt.lock().unwrap().take().unwrap();
    f.register(tool("rewrite.first", echo()).with_required_rewrites(vec![first_receipt]));
    f.register(tool("rewrite.second", echo()).with_required_rewrites(vec![second_receipt]));

    let result = f
        .invoke(call("rewrite.second", json!({})), f.call_context())
        .await;
    assert!(
        matches!(result.outcome(), Ok(ToolOutcome::Completed(_))),
        "second tool failed: {:?}",
        result.outcome()
    );
    let text = match result.outcome() {
        Ok(ToolOutcome::Completed(value)) => value.content.clone(),
        other => panic!("unexpected outcome: {other:?}"),
    };
    assert!(
        text.contains("second"),
        "served by the wrong rewriter: {text}"
    );
    assert!(
        !text.contains("first"),
        "served by the wrong rewriter: {text}"
    );
    for owner in [first, second, f.fiber] {
        assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
    }
}

#[tokio::test]
async fn reflected_dispatch_reenters_the_public_chain_and_the_producer_claim_stays_single() {
    let f = Fixture::new(1).await;
    f.register(tool("recursive.rewrite", echo()));
    let wrappers = Arc::new(AtomicUsize::new(0));
    let visited = wrappers.clone();
    let reflected = Arc::new(AtomicUsize::new(0));
    let did_reflect = reflected.clone();
    let wrapper = Listener::<ToolInputRewriteEvent>::around(move |context, request, next| {
        let visited = visited.clone();
        let did_reflect = did_reflect.clone();
        Box::pin(async move {
            visited.fetch_add(1, Ordering::SeqCst);
            // Reflect once; the reflected chain reaches this wrapper again and
            // must terminate through the terminal instead of recursing forever.
            if did_reflect.swap(1, Ordering::SeqCst) == 0 {
                let context = context.registration_context().unwrap();
                let recursive = context
                    .with_event_routing(EventRouting::TargetAndAncestors(
                        context.event_scope().clone(),
                    ))
                    .events()
                    .dispatch::<ToolInputRewriteEvent>(DispatchMode::Waterfall, request.clone())
                    .unwrap()
                    .waterfall(|_| async { Err(CallbackError::new("recursive tail")) })
                    .await;
                assert!(recursive.is_err());
            }
            next.run(request).await
        })
    });
    let callbacks = Arc::new(AtomicUsize::new(0));
    let called = callbacks.clone();
    let owner = mount(
        &f,
        0,
        Arc::new(move |_| {
            called.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(json!({"single":true})) })
        }),
        vec![wrapper],
    )
    .await;
    let result = f
        .invoke(call("recursive.rewrite", json!({})), f.call_context())
        .await;
    assert!(result.outcome().is_err());
    assert_eq!(result.effective_arguments(), None);
    assert_eq!(result.rewrite_report().applied(), 0);
    slots(&f.host, 0).await;
    for owner in [owner, f.fiber] {
        assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
    }
}

#[tokio::test]
async fn a_registered_required_handler_without_an_actual_producer_claim_cannot_authorize() {
    let f = Fixture::new(1).await;
    let published = Arc::new(Mutex::new(None));
    let callbacks = Arc::new(AtomicUsize::new(0));
    let called = callbacks.clone();
    let owner = f
        .context
        .plugin(
            Wrapped,
            Config {
                base: ToolInputRewriterConfig {
                    scope: f.authority.root_scope(),
                    priority: 0,
                    rewriter: Arc::new(move |_| {
                        called.fetch_add(1, Ordering::SeqCst);
                        Box::pin(async { Ok(json!({"actual":true})) })
                    }),
                },
                wrappers: vec![Listener::<ToolInputRewriteEvent>::around(|_, _, _| {
                    Box::pin(async {
                        Ok(ToolInputRewriteReceipt::new(
                            Arc::new(json!({"forged":true})),
                            (),
                        ))
                    })
                })],
                published: Some(published.clone()),
            },
        )
        .await
        .unwrap();
    let receipt = published.lock().unwrap().take().unwrap();
    let bodies = Arc::new(AtomicUsize::new(0));
    let entered = bodies.clone();
    f.register(
        tool(
            "claimed.required",
            Arc::new(move |_| {
                entered.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(raw_text("must not execute")) })
            }),
        )
        .with_required_rewrites(vec![receipt]),
    );
    let result = f
        .invoke(call("claimed.required", json!({})), f.call_context())
        .await;
    assert!(result.outcome().is_err());
    assert_eq!(result.execution(), ToolExecutionState::NotStarted);
    assert_eq!(callbacks.load(Ordering::SeqCst), 0);
    assert_eq!(bodies.load(Ordering::SeqCst), 0);
    assert_eq!(result.rewrite_report().applied(), 0);
    slots(&f.host, 0).await;
    assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
    assert!(f.fiber.dispose().await.unwrap().cleanup_failures.is_empty());
}
