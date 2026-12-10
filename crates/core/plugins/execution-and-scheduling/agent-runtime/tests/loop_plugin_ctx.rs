//! 验证 Loop 通过 Cordis 查找服务、发送通知和执行 Waterfall。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    ContextAssemblyCompletedEvent, ContextAssemblyOutcome, ContextAssemblyStartedEvent,
    LoopLifecycleWaterfall, LoopPhaseWaterfall, LoopStageEvent,
};
use agent_runtime_contracts::services::execution_and_scheduling::{
    LoopFactory, LoopHandle, LoopLifecycleHook, LoopLifecycleStage, LoopPhaseHook, LoopStage,
};
use codeagent_plugin_agent_runtime::DefaultLoopFactory;
use context_management_contracts::context::service::ContextService;
use cordis_plugin_sdk::{CallbackError, Event, InjectSpec, Listener, PluginRunContext, Runtime};
use core_contracts::CancellationToken;
use std::sync::{Arc, Mutex};

#[path = "support/loop_services.rs"]
mod loop_services;
use loop_services::{
    SessionService, TestContext, final_answer_model, loop_context, model_context, publish_context,
    publish_session_backed_context, publish_sessions, tool_then_final_model,
};

fn input() -> LoopInput {
    LoopInput {
        is_mute: None,
        runtime_id: "rt".into(),
        session_id: "s".into(),
        agent_instance_id: "a".into(),
        submission_id: "sub".into(),
        run_id: "r".into(),
        agent_context: Default::default(),
        prompt: Prompt::text("hello"),
        cancellation: CancellationToken::new(),
        origin: InputOrigin::User,
        limits: LoopLimits::default(),
    }
}

#[tokio::test]
async fn lifecycle_waterfalls_run_at_the_requested_boundaries() {
    use LoopLifecycleStage::*;

    let (_runtime, ctx, _fiber) = host_context().await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let waterfall_calls = calls.clone();
    let input = input();
    let agent_context = input.agent_context.clone();
    ctx.on::<LoopLifecycleWaterfall>(Listener::around(
        move |_, mut args: LoopLifecycleHook, next| {
            let calls = waterfall_calls.clone();
            let agent_context = agent_context.clone();
            Box::pin(async move {
                tokio::task::yield_now().await;
                assert!(Arc::ptr_eq(&args.payload.agent_context, &agent_context));
                assert_eq!(args.session_id.as_str(), "s");
                assert_eq!(args.run_id.as_str(), "r");
                let (label, turn_id) = match args.stage {
                    BeforeLoopStart => {
                        assert_eq!(args.turn_usage, None);
                        ("before loop start", None)
                    }
                    BeforeTurnStart => {
                        assert_eq!(args.turn_usage, None);
                        ("before turn start", Some("r/1"))
                    }
                    AfterTurnEnd => {
                        assert!(args.turn_usage.is_some());
                        ("after turn end", Some("r/1"))
                    }
                    BeforeLoopEnd => {
                        assert_eq!(args.turn_usage, None);
                        ("before loop end", None)
                    }
                };
                assert_eq!(args.turn_id.as_ref().map(|id| id.as_str()), turn_id);
                let previous = args.payload.extras.insert("lifecycle".into(), label.into());
                let expected = match args.stage {
                    BeforeLoopStart => None,
                    BeforeTurnStart => Some("before loop start"),
                    AfterTurnEnd => Some("before turn start"),
                    BeforeLoopEnd => Some("after turn end"),
                };
                assert_eq!(previous.as_deref(), expected);
                calls.lock().unwrap().push(label);
                next.run(args).await
            })
        },
    ))
    .unwrap();
    let event_calls = calls.clone();
    ctx.on(Listener::<LoopStageEvent>::sync(move |_, notice| {
        let label = match notice.properties.stage {
            LoopStage::LoopStart => "loop start",
            LoopStage::TurnStart => "turn start",
            LoopStage::TurnEnd => "turn end",
            LoopStage::Finalized { .. } => "finalized",
            LoopStage::LoopEnd { .. } => "loop end",
            _ => return Ok(()),
        };
        event_calls.lock().unwrap().push(label);
        Ok(())
    }))
    .unwrap();

    let report = DefaultLoopFactory::new()
        .with_plugin_ctx(ctx)
        .create(input)
        .unwrap()
        .run()
        .await;
    assert_eq!(
        *calls.lock().unwrap(),
        [
            "before loop start",
            "loop start",
            "before turn start",
            "turn start",
            "turn end",
            "after turn end",
            "finalized",
            "before loop end",
            "loop end",
        ]
    );
    assert_eq!(report.outcome, LoopOutcome::Completed);
}

/// 每轮结束时监听器拿到该轮的用量和到此刻为止的累计用量；两轮的用量之和等于运行用量。
#[tokio::test]
async fn turn_usage_adds_up_to_the_run_usage() {
    let (_runtime, ctx) = model_context(tool_then_final_model()).await;
    let totals = Arc::new(Mutex::new(Vec::<(UsageSummary, UsageSummary)>::new()));
    let totals_in = Arc::clone(&totals);
    ctx.on::<LoopLifecycleWaterfall>(Listener::around(move |_, hook: LoopLifecycleHook, next| {
        let totals_in = Arc::clone(&totals_in);
        Box::pin(async move {
            if hook.stage == LoopLifecycleStage::AfterTurnEnd {
                totals_in.lock().unwrap().push((
                    hook.turn_usage.clone().expect("set after a turn ends"),
                    hook.run_usage.clone(),
                ));
            }
            next.run(hook).await
        })
    }))
    .unwrap();

    let report = DefaultLoopFactory::new()
        .with_plugin_ctx(ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert_eq!(report.turns.len(), 2, "the tool call opens a second turn");
    let recorded = totals.lock().unwrap().clone();
    assert_eq!(recorded.len(), 2);
    // 每次模型回复的输入用量是 1；工具调用那一轮还计一次工具调用。
    let tool_turn = UsageSummary {
        model_requests: 1,
        prompt_tokens: 1,
        tool_calls: 1,
        ..Default::default()
    };
    assert_eq!(
        recorded[0],
        (tool_turn.clone(), tool_turn),
        "after the first turn the run usage is that turn's usage"
    );
    let final_turn = UsageSummary {
        model_requests: 1,
        prompt_tokens: 1,
        ..Default::default()
    };
    assert_eq!(
        recorded[1],
        (
            final_turn,
            UsageSummary {
                model_requests: 2,
                prompt_tokens: 2,
                tool_calls: 1,
                ..Default::default()
            }
        ),
        "after the second turn the run usage is the sum of both turns"
    );
    assert_eq!(
        recorded[1].1, report.usage,
        "the run usage is the report's usage"
    );
}

#[tokio::test]
async fn lifecycle_waterfall_errors_are_reported_and_open_turns_finalize() {
    use LoopLifecycleStage::*;

    // 运行结束前的 waterfall 出错时，运行结果已经确定，所以结果不受影响。
    for (stage, phase, reason, turn_count, outcome) in [
        (
            BeforeLoopStart,
            ErrorPhase::LoopStart,
            LoopErrorReason::BeforeHook,
            0,
            LoopOutcome::Failed,
        ),
        (
            BeforeTurnStart,
            ErrorPhase::TurnStart,
            LoopErrorReason::BeforeHook,
            1,
            LoopOutcome::Failed,
        ),
        (
            AfterTurnEnd,
            ErrorPhase::TurnEnd,
            LoopErrorReason::AfterHook,
            1,
            LoopOutcome::Failed,
        ),
        (
            BeforeLoopEnd,
            ErrorPhase::LoopEnd,
            LoopErrorReason::BeforeHook,
            1,
            LoopOutcome::Completed,
        ),
    ] {
        let (_runtime, ctx, _fiber) = host_context().await;
        ctx.on::<LoopLifecycleWaterfall>(Listener::around(
            move |_, args: LoopLifecycleHook, next| {
                Box::pin(async move {
                    if args.stage == stage {
                        return Err(CallbackError::new("lifecycle hook rejected"));
                    }
                    next.run(args).await
                })
            },
        ))
        .unwrap();
        let report = DefaultLoopFactory::new()
            .with_plugin_ctx(ctx)
            .create(input())
            .unwrap()
            .run()
            .await;

        assert_eq!(report.outcome, outcome, "{stage:?}");
        assert_eq!(report.turns.len(), turn_count);
        assert!(report.turns.iter().all(|turn| turn.finalize_complete));
        if stage == BeforeTurnStart {
            assert!(
                report.turns[0]
                    .phases
                    .iter()
                    .all(|p| p.result == PhaseResult::NotExecuted)
            );
        }
        assert_eq!(report.errors.len(), 1);
        let error = &report.errors[0];
        assert_eq!((error.phase, error.reason), (phase, reason));
        let expected_turn = matches!(stage, BeforeTurnStart | AfterTurnEnd).then_some("r/1");
        assert_eq!(error.turn_id.as_ref().map(|id| id.as_str()), expected_turn);
    }
}

#[tokio::test]
async fn cordis_waterfall_precedes_notifications_for_executed_phases() {
    let (_runtime, ctx, _fiber) = host_context().await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let waterfall_calls = calls.clone();
    ctx.on::<LoopPhaseWaterfall>(Listener::around(move |_, mut args: LoopPhaseHook, next| {
        let calls = waterfall_calls.clone();
        Box::pin(async move {
            tokio::task::yield_now().await;
            assert_eq!(args.session_id.as_str(), "s");
            assert_eq!(args.run_id.as_str(), "r");
            assert_eq!(args.turn_id.as_str(), "r/1");
            let step = match (args.phase, args.result) {
                (Phase::ContextAssembly, None) => 0i32,
                (Phase::ContextAssembly, Some(PhaseResult::Completed)) => 1i32,
                (Phase::ModelRequest, None) => 2i32,
                (Phase::ModelRequest, Some(PhaseResult::Completed)) => 3i32,
                unexpected => panic!("unexpected Phase Waterfall input {unexpected:?}"),
            };
            let previous = args
                .payload
                .extras
                .insert("phase-step".into(), step.to_string());
            assert_eq!(previous, (step > 0i32).then(|| (step - 1i32).to_string()));
            calls
                .lock()
                .unwrap()
                .push(("waterfall", args.phase, args.result));
            next.run(args).await
        })
    }))
    .unwrap();
    let event_calls = calls.clone();
    ctx.on(Listener::<LoopStageEvent>::sync(move |_, notice| {
        let (phase, result) = match notice.properties.stage {
            LoopStage::Before(phase) => (phase, None),
            LoopStage::After { phase, result, .. } => (phase, Some(result)),
            _ => return Ok(()),
        };
        event_calls.lock().unwrap().push(("emit", phase, result));
        Ok(())
    }))
    .unwrap();
    let report = DefaultLoopFactory::default()
        .with_plugin_ctx(ctx)
        .create(input())
        .unwrap()
        .run()
        .await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    let calls = calls.lock().unwrap();
    let mut expected: Vec<_> = [Phase::ContextAssembly, Phase::ModelRequest]
        .into_iter()
        .flat_map(|phase| {
            [
                ("waterfall", phase, None),
                ("emit", phase, None),
                ("waterfall", phase, Some(PhaseResult::Completed)),
                ("emit", phase, Some(PhaseResult::Completed)),
            ]
        })
        .collect();
    expected.push(("emit", Phase::ToolExecution, Some(PhaseResult::NotExecuted)));
    assert_eq!(*calls, expected);
}

#[tokio::test]
async fn after_phase_waterfall_error_preserves_the_result_and_skips_later_phases() {
    let phases = [
        Phase::ContextAssembly,
        Phase::ModelRequest,
        Phase::ToolExecution,
    ];
    for (index, failed_phase) in phases.into_iter().enumerate() {
        let (_runtime, ctx) = model_context(tool_then_final_model()).await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let observed = calls.clone();
        ctx.on::<LoopPhaseWaterfall>(Listener::around(move |_, args: LoopPhaseHook, next| {
            let observed = observed.clone();
            Box::pin(async move {
                observed.lock().unwrap().push((args.phase, args.result));
                if args.phase == failed_phase && args.result.is_some() {
                    return Err(CallbackError::new("after phase hook rejected"));
                }
                next.run(args).await
            })
        }))
        .unwrap();
        let report = DefaultLoopFactory::new()
            .with_plugin_ctx(ctx)
            .create(input())
            .unwrap()
            .run()
            .await;

        assert_eq!(report.outcome, LoopOutcome::Failed);
        let turn = &report.turns[0];
        assert!(turn.finalize_complete);
        assert_eq!(turn.errors.len(), 1);
        assert_eq!(turn.errors[0].phase, failed_phase.into());
        assert_eq!(turn.errors[0].reason, LoopErrorReason::AfterHook);
        assert_eq!(turn.phases.len(), phases.len());
        for (i, record) in turn.phases.iter().enumerate() {
            assert_eq!(record.phase, phases[i]);
            if i <= index {
                assert_eq!(record.result, PhaseResult::Completed);
            } else {
                assert_eq!(record.result, PhaseResult::NotExecuted);
                assert_eq!(
                    record.skipped,
                    Some(SkipReason::PriorError(LoopErrorReason::AfterHook))
                );
            }
        }
        let expected: Vec<_> = phases[..=index]
            .iter()
            .flat_map(|&phase| [(phase, None), (phase, Some(PhaseResult::Completed))])
            .collect();
        assert_eq!(*calls.lock().unwrap(), expected);
    }
}

/// 挂载一个空插件，返回它的宿主上下文和用于退役的 Fiber 句柄。
///
/// 宿主发布了上下文和会话服务的替身；两者都是 Loop 的必需依赖。
async fn host_context() -> (Runtime, PluginRunContext, cordis_plugin_sdk::FiberHandle) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    // 上下文服务与会话服务都是 Loop 的必需依赖。
    publish_session_backed_context(&runtime).await;
    let inject = InjectSpec::none()
        .require::<ContextService>()
        .require::<SessionService>();
    let (plugin_ctx, fiber) = loop_context(&runtime, inject).await;
    (runtime, plugin_ctx, fiber)
}

/// SDV for `<DefaultLoopFactory as LoopFactory>::create` 的宿主上下文复制
///
/// # Brief
/// 1. 用插件 `apply` 取得的 `PluginRunContext` 装配工厂并创建句柄。
/// 2. 断言句柄在 `run` 前后都能取到上下文，且它跟随源插件的代次状态。
#[tokio::test]
async fn sdv_loop_handle_exposes_plugin_ctx_injected_into_factory() {
    let (_runtime, plugin_ctx, fiber) = host_context().await;
    let handle = DefaultLoopFactory::default()
        .with_plugin_ctx(plugin_ctx.clone())
        .create(input())
        .unwrap();
    let exposed = handle
        .plugin_ctx()
        .expect("factory context is copied to the handle");
    assert!(!exposed.is_cancelled());

    let report = handle.run().await;
    assert_eq!(report.outcome, LoopOutcome::Completed);
    assert!(!handle.plugin_ctx().unwrap().is_cancelled());

    fiber.dispose().await.unwrap();
    assert!(plugin_ctx.is_cancelled());
    assert!(
        handle.plugin_ctx().unwrap().is_cancelled(),
        "the handle must share the generation of the injected context"
    );
}

#[tokio::test]
async fn loop_gets_or_creates_session_context_through_cordis() {
    let context = TestContext::default();
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let sessions = publish_sessions(&runtime).await;
    context.attach_sessions(&sessions);
    publish_context(&runtime, context.clone()).await;
    let (plugin_ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<ContextService>()
            .require::<SessionService>(),
    )
    .await;
    let factory = DefaultLoopFactory::new().with_plugin_ctx(plugin_ctx);
    for _ in 0i32..2i32 {
        let report = factory.create(input()).unwrap().run().await;
        assert_eq!(report.outcome, LoopOutcome::Completed);
    }
    assert_eq!(
        context.events(),
        ["get", "create", "snapshot", "get", "snapshot"]
    );
}

/// SDV for `<DefaultLoopFactory as LoopFactory>::create` 未注入宿主上下文的缺省行为
///
/// # Brief
/// 1. 用未装配上下文的默认工厂创建句柄。
/// 2. 断言 `plugin_ctx()` 为 `None`；会话服务是必需依赖，Run 在写入用户输入处失败，不开启轮次。
#[tokio::test]
async fn sdv_loop_handle_without_plugin_ctx_fails_before_the_first_turn() {
    let handle = DefaultLoopFactory::default().create(input()).unwrap();
    assert!(handle.plugin_ctx().is_none());

    let report = handle.run().await;
    assert_eq!(report.outcome, LoopOutcome::Failed);
    assert_eq!(report.usage.model_requests, 0);
    assert_eq!(report.turns.len(), 0);
    let error = &report.errors[0];
    assert_eq!(error.phase, ErrorPhase::LoopStart);
    assert_eq!(error.reason, LoopErrorReason::HandlerFailed);
}

/// 上下文组装的业务调用有开始和结束事件，结束事件带组装出的消息条数。
/// 运行时发布的通知都带统一的外层：标识、类型、时间、来源和版本由外层固定。
macro_rules! assert_envelope {
    ($payload:expr, $name:expr) => {{
        assert!(!$payload.uuid.is_empty(), "uuid is filled");
        assert_eq!($payload.r#type, $name);
        assert_eq!($payload.source.as_deref(), Some("agent-runtime"));
        let session = $payload.properties.session_id.to_string();
        assert_eq!(
            $payload.session_id.as_deref(),
            Some(session.as_str()),
            "envelope names the session"
        );
        assert_eq!($payload.version, "v1");
        assert_eq!($payload.timestamp.len(), 24, "RFC 3339 with milliseconds");
        assert!(($payload.timestamp).ends_with('Z'), "timestamp is UTC");
    }};
}

#[tokio::test]
async fn context_assembly_publishes_started_and_completed() {
    let (_runtime, plugin_ctx) = loop_services::model_context(final_answer_model()).await;
    let seen = Arc::new(Mutex::new(Vec::<(&'static str, String)>::new()));
    {
        let sink = seen.clone();
        plugin_ctx
            .on(Listener::<ContextAssemblyStartedEvent>::sync(
                move |_, payload| {
                    sink.lock().unwrap().push((
                        ContextAssemblyStartedEvent::NAME,
                        payload.properties.turn_id.to_string(),
                    ));
                    assert_envelope!(payload, ContextAssemblyStartedEvent::NAME);
                    Ok(())
                },
            ))
            .unwrap();
    }
    {
        let sink = seen.clone();
        plugin_ctx
            .on(Listener::<ContextAssemblyCompletedEvent>::sync(
                move |_, payload| {
                    assert_envelope!(payload, ContextAssemblyCompletedEvent::NAME);
                    let detail = match payload.properties.outcome {
                        ContextAssemblyOutcome::Completed { message_count } => {
                            format!("{}:{}", payload.properties.turn_id, message_count)
                        }
                        ContextAssemblyOutcome::Failed { reason, .. } => {
                            format!("{}:{:?}", payload.properties.turn_id, reason)
                        }
                    };
                    sink.lock()
                        .unwrap()
                        .push((ContextAssemblyCompletedEvent::NAME, detail));
                    Ok(())
                },
            ))
            .unwrap();
    }
    let report = DefaultLoopFactory::new()
        .with_plugin_ctx(plugin_ctx)
        .create(input())
        .unwrap()
        .run()
        .await;

    let seen = seen.lock().unwrap().clone();
    let names: Vec<&str> = seen.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "agent-runtime/loop.context_assembly_started",
            "agent-runtime/loop.context_assembly_completed",
        ]
    );
    assert_eq!(seen[0].1, seen[1].1.split(':').next().unwrap());
    assert!(seen[1].1.ends_with(":1"), "one user message is assembled");
    assert_eq!(report.outcome, LoopOutcome::Completed);
}
