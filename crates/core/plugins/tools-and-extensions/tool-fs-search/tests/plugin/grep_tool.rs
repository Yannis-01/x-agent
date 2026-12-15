//! Real registered Grep lifecycle over Runtime, FS, Native and ISEP providers.
use crate::{grep_support, grep_tool_support as support, runtime_support};
use codeagent_plugin_tool_runtime::{
    ToolAskHandlerConfig, ToolAskHandlerPlugin, ToolBeforePolicyConfig, ToolBeforePolicyPlugin,
};

use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use support::*;
use tool_execution_contracts::*;

#[tokio::test]
async fn common_before_ask_and_guards_run_on_frozen_input_before_any_search_effect() {
    for mode in 0..5 {
        let id = ToolPolicyId::new();
        let guard_calls = Arc::new(AtomicUsize::new(0));
        let counted = guard_calls.clone();
        let f = Fixture::configured(|config| {
            config.required_before = vec![id.clone()];
            config.guards = vec![Arc::new(move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    Ok(if mode == 2 || mode == 3 {
                        ToolGuardDecision::Deny {
                            reason: "guard refused".into(),
                        }
                    } else {
                        ToolGuardDecision::Allow
                    })
                })
            })];
        })
        .await;
        f.backend.file("main/a.txt", "hit\n");
        let seen = Arc::new(AtomicUsize::new(0));
        let counted = seen.clone();
        let expected_path = f.backend.main.join("a.txt");
        let policy = f
            .backend
            .runtime
            .context()
            .plugin(
                ToolBeforePolicyPlugin,
                ToolBeforePolicyConfig {
                    id,
                    scope: f.authority.root_scope(),
                    priority: 0,
                    evaluator: Arc::new(move |input| {
                        assert_eq!(input.effective_arguments()["path"], json!(expected_path));
                        assert_eq!(input.effective_arguments()["head_limit"], 250);
                        counted.fetch_add(1, Ordering::SeqCst);
                        Box::pin(async move {
                            Ok(match mode {
                                0 => PreToolDecision::Deny {
                                    code: None,
                                    reason: "before refused".into(),
                                },
                                1 | 3 => PreToolDecision::Ask {
                                    reason: "one call only".into(),
                                },
                                _ => PreToolDecision::Allow,
                            })
                        })
                    }),
                    middleware: vec![],
                },
            )
            .await
            .unwrap();
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let ask = if mode == 3 {
            Some(
                f.backend
                    .runtime
                    .context()
                    .plugin(
                        ToolAskHandlerPlugin,
                        ToolAskHandlerConfig {
                            scope: f.authority.root_scope(),
                            priority: 0,
                            handler: Arc::new(move |_| {
                                counted.fetch_add(1, Ordering::SeqCst);
                                Ok(ToolAskRoute::Handle(Box::pin(async {
                                    Ok(AskResolution::Allow)
                                })))
                            }),
                            middleware: vec![],
                        },
                    )
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let invocation = f
            .invoke(json!({"pattern":"hit","path":"a.txt","mode":"content"}))
            .await;
        f.idle().await;
        let native = f.backend.native.snapshot();
        if let Some(ask) = ask {
            ask.dispose().await.unwrap();
        }
        policy.dispose().await.unwrap();
        f.close().await;
        assert!(seen.load(Ordering::SeqCst) >= 1);
        match mode {
            1 => assert_eq!(invocation.outcome(), &Err(ToolRuntimeError::Unavailable)),
            4 => {
                assert!(!result(&invocation).is_error);
                assert_eq!(native.released_total, 1);
            }
            _ => assert!(matches!(
                invocation.outcome(),
                Ok(ToolOutcome::Denied { .. })
            )),
        }
        if mode != 4 {
            assert_eq!(native.released_total, 0);
            assert_eq!(invocation.execution(), ToolExecutionState::NotStarted);
        }
        assert_eq!(asked.load(Ordering::SeqCst), usize::from(mode == 3));
        assert_eq!(guard_calls.load(Ordering::SeqCst) == 0, mode < 2);
    }
}

#[tokio::test]
async fn actual_registered_grep_keeps_native_and_runtime_owners_until_controlled_release() {
    let slow = grep_support::slow_engine();
    for mode in 0..4 {
        let f = Fixture::configured(|config| {
            config.options.program = slow.program.clone().into();
            if mode == 2 {
                config.options.timeout = Duration::from_millis(500);
            }
        })
        .await;
        f.backend.file("main/a.txt", "hit\n");
        let context = f.context();
        let cancellation = context.request().cancellation_token.clone();
        let prepared = match f
            .runtime
            .prepare(
                runtime_support::call(
                    "Grep",
                    json!({"pattern":"hit","path":"a.txt","mode":"content"}),
                ),
                context,
            )
            .await
            .unwrap()
        {
            ToolPreparation::Ready(prepared) => prepared,
            _ => panic!("expected actual ready call"),
        };
        let runtime = f.runtime.clone();
        let waiting = tokio::spawn(async move { runtime.invoke(prepared).await.unwrap() });
        f.backend.occupied().await;
        let invocation = match mode {
            0 => {
                cancellation.cancel();
                Some(waiting.await.unwrap())
            }
            1 => {
                waiting.abort();
                let _ = waiting.await;
                assert_eq!(f.backend.native.snapshot().occupied, 1);
                assert!(!cancellation.is_cancelled());
                cancellation.cancel();
                None
            }
            2 => Some(waiting.await.unwrap()),
            _ => {
                assert!(f.tool.dispose().await.unwrap().cleanup_failures.is_empty());
                Some(waiting.await.unwrap())
            }
        };
        f.idle().await;
        assert_eq!(f.backend.native.snapshot().occupied, 0);
        assert_eq!(f.host.active_calls(), 0);
        assert_eq!(f.host.active_execution_tasks(), 0);
        let original_cancelled = cancellation.is_cancelled();
        f.close().await;
        match mode {
            0 => assert_eq!(
                invocation.unwrap().outcome(),
                &Err(ToolRuntimeError::Cancelled)
            ),
            1 => assert!(invocation.is_none()),
            2 => crate::support::assert_execution_failure(
                &invocation.unwrap(),
                ToolRuntimeError::Timeout,
            ),
            _ => crate::support::assert_execution_failure(
                &invocation.unwrap(),
                ToolRuntimeError::Unavailable,
            ),
        }
        assert_eq!(original_cancelled, mode <= 1);
    }
}
#[tokio::test]
async fn the_definition_rejects_an_absent_exact_required_rewriter() {
    let f = Fixture::new().await;
    f.backend.file("main/a.txt", "hit\n");
    f.retire_rewriter().await;
    let prepared = f.prepare(json!({"pattern": "hit"})).await;
    let ToolPreparation::Finished(result) = prepared else {
        panic!("a retired rewriter must finish before dispatch");
    };
    assert!(matches!(result.execution(), ToolExecutionState::NotStarted));
    assert!(matches!(
        result.outcome(),
        Err(ToolRuntimeError::Unavailable)
    ));
    assert_eq!(f.backend.kia.checked.load(Ordering::SeqCst), 0);
}
