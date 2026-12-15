//! A replacement owner must obtain a new Ask from the current policies.
#[path = "support/runtime.rs"]
mod support;

use codeagent_plugin_tool_runtime::{
    ToolAskHandlerConfig, ToolAskHandlerPlugin, ToolBeforePolicyConfig, ToolBeforePolicyPlugin,
};
use cordis_plugin_sdk::{DispatchMode, EventRouting, Listener};
use core_runtime_services::recovery::{
    ApprovalBridge, ApprovalStatus, approval_bridge, with_approval_bridge,
};
use serde_json::json;
use std::{
    error::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use support::{Fixture, call, raw_text, tool};
use tool_execution_contracts::*;

#[tokio::test]
async fn dispatch_requires_a_fresh_allow_for_the_same_prepared_tool() {
    let f = Fixture::new(1).await;
    let bodies = Arc::new(AtomicUsize::new(0));
    let effects = bodies.clone();
    let definition = tool(
        "Read",
        Arc::new(move |_| {
            effects.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(raw_text("done")) })
        }),
    );
    let scope = f.authority.root_scope();
    let registration = ToolRegistrationOptions::new(
        ToolRegistrationOwner::new(),
        ToolSourceId::new("codeagent/tool/read").unwrap(),
    );
    f.service
        .register(&scope, definition, registration)
        .unwrap();
    // Simulate cold project settings: each callback must retain its own
    // bridge even if Cordis moves the continuation to the microtask executor.
    let rewrites = Arc::new(AtomicUsize::new(0));
    let observed = rewrites.clone();
    let (_, rewriter) = f
        .install_rewriter(
            scope.clone(),
            0,
            Arc::new(move |input| {
                let observed = observed.clone();
                Box::pin(async move {
                    tokio::task::yield_now().await;
                    let bridge = approval_bridge().expect("rewrite lost its approval owner");
                    let original = observed.fetch_add(1, Ordering::SeqCst) == 0;
                    assert_eq!(bridge.resume().is_none(), original);
                    Ok(input.arguments().clone())
                })
            }),
        )
        .await;
    let policy = Arc::new(AtomicUsize::new(0));
    let mode = policy.clone();
    let _before = f
        .context
        .plugin(
            ToolBeforePolicyPlugin,
            ToolBeforePolicyConfig {
                id: ToolPolicyId::new(),
                scope: scope.clone(),
                priority: 0,
                middleware: vec![],
                evaluator: Arc::new(move |_| {
                    let decision = match mode.load(Ordering::SeqCst) {
                        1 => PreToolDecision::Allow,
                        2 => PreToolDecision::Deny {
                            code: None,
                            reason: "access revoked".into(),
                        },
                        3 => PreToolDecision::Ask {
                            reason: "policy changed".into(),
                        },
                        _ => PreToolDecision::Ask {
                            reason: "file approval".into(),
                        },
                    };
                    Box::pin(async move {
                        tokio::task::yield_now().await;
                        assert!(approval_bridge().is_some());
                        Ok(decision)
                    })
                }),
            },
        )
        .await
        .unwrap();
    let visits = Arc::new(AtomicUsize::new(0));
    let count = visits.clone();
    let _ask = f
        .context
        .plugin(
            ToolAskHandlerPlugin,
            ToolAskHandlerConfig {
                scope,
                priority: 0,
                middleware: vec![],
                handler: Arc::new(move |_| {
                    let ask = count.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolAskRoute::Handle(Box::pin(async move {
                        tokio::task::yield_now().await;
                        let bridge = approval_bridge().unwrap();
                        if ask == 1 {
                            // An unrelated handler's Allow never satisfies a resumed request.
                            return Ok(AskResolution::Allow);
                        }
                        let proof = bridge.ask_proof().unwrap();
                        let expires = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap()
                            .as_millis() as u64
                            + 30000;
                        assert!(bridge.arm(json!({"tool":proof, "expires_ms":expires})));
                        let _ = bridge.settle_approval(true);
                        Ok(AskResolution::Allow)
                    })))
                }),
            },
        )
        .await
        .unwrap();
    let saved = Arc::new(Mutex::new(None));
    let point = saved.clone();
    let original = ApprovalBridge::new(None, move |proof| {
        if proof.is_some() {
            *point.lock().unwrap() = proof;
            ApprovalStatus::Pending
        } else {
            ApprovalStatus::Transferred
        }
    });
    let args = json!({"value":"v1"});
    let _ = with_approval_bridge(
        Some(original.clone()),
        f.invoke(call("Read", args.clone()), f.call_context()),
    )
    .await;
    assert!(original.status() == ApprovalStatus::Transferred);
    assert_eq!(bodies.load(Ordering::SeqCst), 0);
    let proof = saved.lock().unwrap().clone().unwrap();
    for (mode, input) in [
        (1, args.clone()),
        (2, args.clone()),
        (3, args.clone()),
        (0, json!({"value":"v2"})),
        (0, args.clone()),
        (0, args.clone()),
    ] {
        policy.store(mode, Ordering::SeqCst);
        let resumed = ApprovalBridge::new(Some(proof.clone()), |proof| {
            if proof.is_some() {
                ApprovalStatus::Pending
            } else {
                ApprovalStatus::Resolved
            }
        });
        let result = with_approval_bridge(
            Some(resumed.clone()),
            f.invoke(call("Read", input), f.call_context()),
        )
        .await;
        if resumed.admitted() {
            assert!(matches!(result.outcome(), Ok(ToolOutcome::Completed(_))));
        } else {
            assert!(resumed.status() == ApprovalStatus::Invalid);
            assert_eq!(bodies.load(Ordering::SeqCst), 0);
        }
    }
    assert_eq!(visits.load(Ordering::SeqCst), 3);
    assert_eq!(bodies.load(Ordering::SeqCst), 1);
    assert_eq!(rewrites.load(Ordering::SeqCst), 7);
    rewriter.dispose().await.unwrap();
    f.fiber.dispose().await.unwrap();
}

async fn invoke_with_ask_middleware(
    middleware: Listener<ToolAskEvent>,
    visits: Arc<AtomicUsize>,
) -> Arc<ToolInvocationResult> {
    let fixture = Fixture::new(1).await;
    fixture.register(tool("Read", support::echo()));
    let scope = fixture.authority.root_scope();
    let before = fixture
        .context
        .plugin(
            ToolBeforePolicyPlugin,
            ToolBeforePolicyConfig {
                id: ToolPolicyId::new(),
                scope: scope.clone(),
                priority: 0,
                middleware: vec![],
                evaluator: Arc::new(|_| {
                    Box::pin(async {
                        Ok(PreToolDecision::Ask {
                            reason: "approval".into(),
                        })
                    })
                }),
            },
        )
        .await
        .unwrap();
    let ask = fixture
        .context
        .plugin(
            ToolAskHandlerPlugin,
            ToolAskHandlerConfig {
                scope,
                priority: 0,
                middleware: vec![middleware],
                handler: Arc::new(move |_| {
                    visits.fetch_add(1, Ordering::SeqCst);
                    Ok(ToolAskRoute::Handle(Box::pin(async {
                        Ok(AskResolution::Allow)
                    })))
                }),
            },
        )
        .await
        .unwrap();
    let result = fixture
        .invoke(call("Read", json!({})), fixture.call_context())
        .await;
    for owner in [ask, before, fixture.fiber] {
        assert!(owner.dispose().await.unwrap().cleanup_failures.is_empty());
    }
    result
}

#[tokio::test]
async fn ask_middleware_can_continue_to_the_handler() {
    let wrappers = Arc::new(AtomicUsize::new(0));
    let visited = wrappers.clone();
    let middleware = Listener::<ToolAskEvent>::around(move |_, request, next| {
        visited.fetch_add(1, Ordering::SeqCst);
        Box::pin(next.run(request))
    });
    let visits = Arc::new(AtomicUsize::new(0));
    let result = invoke_with_ask_middleware(middleware, visits.clone()).await;
    assert_eq!(wrappers.load(Ordering::SeqCst), 1);
    assert_eq!(visits.load(Ordering::SeqCst), 1);
    assert!(matches!(result.outcome(), Ok(ToolOutcome::Completed(_))));
}

#[tokio::test]
async fn reflected_ask_dispatch_rejects_reentering_the_same_listener() {
    let wrappers = Arc::new(AtomicUsize::new(0));
    let visited = wrappers.clone();
    let reflected = Arc::new(Mutex::new(None));
    let observed = reflected.clone();
    let middleware = Listener::<ToolAskEvent>::around(move |context, request, _| {
        let first = visited.fetch_add(1, Ordering::SeqCst) == 0;
        let observed = observed.clone();
        Box::pin(async move {
            if first {
                let context = context.registration_context().unwrap();
                let result = context
                    .with_event_routing(EventRouting::TargetAndAncestors(
                        context.event_scope().clone(),
                    ))
                    .events()
                    .dispatch::<ToolAskEvent>(DispatchMode::Waterfall, request)
                    .unwrap()
                    .waterfall(|_| async { Ok(AskResolution::Allow) })
                    .await;
                *observed.lock().unwrap() =
                    Some(result.map_err(|error| error.source().unwrap_or(&error).to_string()));
            }
            Ok(AskResolution::Allow)
        })
    });
    let visits = Arc::new(AtomicUsize::new(0));
    let result = invoke_with_ask_middleware(middleware, visits.clone()).await;
    let reflected = reflected.lock().unwrap();
    assert!(
        matches!(reflected.as_ref(), Some(Err(message)) if message == "Ask layer cannot start"),
        "{reflected:?}"
    );
    assert_eq!(wrappers.load(Ordering::SeqCst), 1);
    assert_eq!(visits.load(Ordering::SeqCst), 0);
    assert!(matches!(
        result.outcome(),
        Err(ToolRuntimeError::Unavailable)
    ));
}

#[test]
fn opaque_and_stateful_handles_do_not_cross_boots() {
    let bridge = ApprovalBridge::new(None, |_| panic!("no journal call"));
    for (source, name) in [
        ("codeagent/tool/Bash", "Bash"),
        ("codeagent/tool/PowerShell", "PowerShell"),
    ] {
        assert!(bridge.can_reissue(source, name, &json!({"run_in_background":false})));
        assert!(!bridge.can_reissue(source, name, &json!({"run_in_background":true})));
        assert!(!bridge.can_reissue(source, name, &json!({})));
    }
    for (source, name) in [
        ("codeagent/tool/edit", "Edit"),
        ("codeagent/tool/write", "Write"),
        ("external", "Read"),
        ("codeagent/tool/read", "Alias"),
    ] {
        assert!(!bridge.can_reissue(source, name, &json!({})));
    }
    assert!(bridge.external_hook());
    assert!(!bridge.bind_ask(json!({}), std::time::Instant::now()));
    assert!(bridge.status() == ApprovalStatus::Initial);
    let restored = ApprovalBridge::new(Some(json!({})), |_| panic!("no journal call"));
    assert!(!restored.external_hook());
    assert!(restored.status() == ApprovalStatus::Invalid);
}
