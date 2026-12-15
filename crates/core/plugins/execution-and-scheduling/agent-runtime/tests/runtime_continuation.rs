//! Run 结算后的续推：Runtime 占位、询问监听器、复核后启动下一 Run。
//!
//! 前半部分是续推成立之前的前提：每条输入的来源和限额随受理进入队列，由活动 Run 原样交给 Loop。
//! 后半部分是结算的三段结构：写完终态后，在询问插件是否续推期间实例保持占用（不进入空闲），
//! 插件决定续推时以新的输入启动下一次 Run。

#[path = "support/mod.rs"]
mod support;

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use agent_runtime_contracts::services::execution_and_scheduling::events::{
    self as ev, RunContinuation, RunContinuationInput, RunContinuationWaterfall,
};
use codeagent_plugin_agent_runtime::{AgentRuntimeController, AgentRuntimePlugin};
use cordis_plugin_sdk::{Listener, PluginRunContext, ServiceLease};
use futures_util::{FutureExt, StreamExt};
use std::sync::{Arc, Mutex};
use support::controlled_loop::{ControlledFactory, Driver, controlled};
use tokio::sync::mpsc;

fn request(session: &str, text: &str) -> RunAgentRequest {
    RunAgentRequest::new(
        session.into(),
        Prompt::text(text),
        AgentOptions::new(session.into(), "main"),
    )
}

/// 等到下一次 Run 开始并把它的控制交给测试；一直没有 Run 开始时超时失败。
///
/// 等待带超时：预期没有续推而测试写错了的时候，得到的是明确的失败，不是一直挂起。
async fn next_run(calls: &mut mpsc::UnboundedReceiver<Driver>) -> Driver {
    tokio::time::timeout(std::time::Duration::from_secs(5), calls.recv())
        .await
        .expect("a run must start")
        .expect("the runtime is still alive")
}

/// 用户提交、未声明限额的输入以用户来源到达 Loop，限额是不设上限的默认值。
#[tokio::test]
async fn a_user_input_reaches_the_loop_with_a_user_origin_and_default_limits() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "hello")).await.unwrap();
    let driver = next_run(&mut calls).await;
    assert_eq!(driver.input.origin, InputOrigin::User);
    assert_eq!(driver.input.limits, LoopLimits::default());
    driver.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 调用方在请求里声明的限额必须到达 Loop：经 run_agent 设置的限额对这次 Run 生效。
#[tokio::test]
async fn a_request_with_limits_reaches_the_loop_with_them() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let limits = LoopLimits {
        max_turns: Some(3),
        ..Default::default()
    };
    let mut limited = request("s", "hello");
    limited.limits = limits.clone();
    let receipt = runtime.run_agent(limited).await.unwrap();
    let driver = next_run(&mut calls).await;
    assert_eq!(driver.input.limits, limits);
    assert_eq!(driver.input.origin, InputOrigin::User);
    driver.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 会话已有实例时，输入经复用实例的受理路径进入 Run；请求里的限额同样要到达 Loop。
#[tokio::test]
async fn a_request_with_limits_reaches_the_loop_when_the_instance_is_reused() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    // 第一条输入建立会话的实例，不带限额。
    let first = runtime.run_agent(request("s", "first")).await.unwrap();
    next_run(&mut calls).await.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(first.submission_id)
        .await
        .unwrap();
    let limits = LoopLimits {
        max_turns: Some(3),
        ..Default::default()
    };
    let mut limited = request("s", "second");
    limited.limits = limits.clone();
    let receipt = runtime.run_agent(limited).await.unwrap();
    let driver = next_run(&mut calls).await;
    assert_eq!(driver.input.limits, limits);
    assert_eq!(driver.input.origin, InputOrigin::User);
    driver.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

// ---------------------------------------------------------------------------
// 限额生效：真实 Loop 按每次 Run 的限额停止
// ---------------------------------------------------------------------------

/// 挂着真实 Agent Runtime 插件的宿主。
struct RealHost {
    /// 宿主必须在测试期间保持存活，否则插件的运行上下文会提前关闭。
    _host: cordis_plugin_sdk::Runtime,
    /// 插件发布的服务：提交输入、等待结果、关闭。
    service: ServiceLease<AgentRuntimeService>,
    /// 与插件同一代次的运行上下文：测试把续推监听器登记在这里。
    ctx: PluginRunContext,
}

/// 装配宿主：发布给定的模型，挂载 Agent Runtime 插件（真实的 Loop），返回它的服务。
async fn real_host(
    model: impl model_access_contracts::inference::LlmRuntimeApi + 'static,
) -> RealHost {
    let test_context = support::context_test_context().await;
    support::loop_services::publish_model(&test_context.host, model).await;
    let context = test_context.host.context();
    let _activation = context.plugin(AgentRuntimePlugin, None).await.unwrap();
    let service = context.lease::<AgentRuntimeService>().unwrap();
    RealHost {
        _host: test_context.host,
        service,
        ctx: test_context.ctx,
    }
}

/// 提交一条输入并等待它结束，返回这次 Run 的报告。
async fn submitted(host: &RealHost, request: RunAgentRequest) -> RunReport {
    let receipt = host.service.api.run_agent(request).await.unwrap();
    let result = host
        .service
        .api
        .wait_submission(&"s".into(), &receipt.submission_id)
        .await
        .unwrap();
    let SubmissionOutcome::Executed(report) = result.outcome else {
        panic!("expected an executed run, got {:?}", result.outcome);
    };
    report
}

/// 等会话 `s` 的实例回到空闲；一直不空闲时超时失败。
///
/// 续推启动的 Run 不是调用方等待的那条提交，它的结束只能通过对外状态观察。
async fn wait_until_idle(host: &RealHost) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let status = host.service.api.status(&"s".into()).unwrap();
            if status.agent_state.status == VisibilityStatus::Idle {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the instance must become idle");
}

/// 按脚本回答的模型：脚本里的每一项对应一次模型请求，为真时给出最终答复，为假时要求调用工具；
/// 请求次数超出脚本后一律给出最终答复。
///
/// 每个测试因此都能自己结束：限额没有生效时，模型最终也会给出最终答复，测试得到的是
/// 断言失败，而不是一直等待。
fn scripted_model(
    final_answers: impl IntoIterator<Item = bool>,
) -> impl model_access_contracts::inference::LlmRuntimeApi + 'static {
    let script = final_answers.into_iter().collect::<Vec<_>>();
    let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    support::loop_services::TestModel(move |_| {
        let request = requests.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let final_answer = script.get(request).copied().unwrap_or(true);
        Ok(support::loop_services::prepared(move |_| {
            let chunks = if final_answer {
                vec![support::loop_services::final_answer()]
            } else {
                support::loop_services::tool_call_answer()
            };
            futures_util::stream::iter(chunks).boxed()
        }))
    })
}

/// 调用方在请求里声明的限额对这次 Run 生效：到达轮数上限时运行停止。
#[tokio::test]
async fn request_limits_cap_the_run() {
    // 模型前三次请求都要求调用工具：没有限额时这次 Run 要到第四次请求才结束。
    let host = real_host(scripted_model([false, false, false])).await;
    let mut limited = request("s", "start");
    limited.limits = LoopLimits {
        max_turns: Some(2),
        ..Default::default()
    };

    let report = submitted(&host, limited).await;

    assert_eq!(report.outcome, LoopOutcome::Stopped, "{report:?}");
    assert_eq!(
        report.stop_reason,
        Some(StopReason::MaxTurns),
        "限额由这次 Run 的输入给出"
    );
    assert_eq!(report.turn_count, 2, "到达上限后不再开启下一轮");
    host.service
        .api
        .shutdown(ShutdownMode::Graceful)
        .await
        .unwrap();
}

/// 没有声明限额的请求不设上限：模型给出最终答复之前，Run 不会因为轮数停下。
#[tokio::test]
async fn a_request_without_limits_runs_until_the_model_answers() {
    // 前两次请求要求调用工具，第三次请求给出最终答复。
    let host = real_host(scripted_model([false, false])).await;

    let report = submitted(&host, request("s", "start")).await;

    assert_eq!(report.outcome, LoopOutcome::Completed, "{report:?}");
    assert_eq!(report.turn_count, 3);
    assert_eq!(report.stop_reason, None);
    host.service
        .api
        .shutdown(ShutdownMode::Graceful)
        .await
        .unwrap();
}

/// 续推决定里给出的限额对续推启动的 Run 生效：第一次 Run 不带限额，续推的 Run 在一轮后停下。
#[tokio::test]
async fn continuation_limits_cap_the_next_run() {
    // 第一次请求给出最终答复，第一次 Run 只有一轮就完成；之后三次请求都要求调用工具。
    let host = real_host(scripted_model([true, false, false, false])).await;
    let decisions = Arc::new(Mutex::new(Vec::<(LoopOutcome, Option<StopReason>)>::new()));
    let decisions_in = Arc::clone(&decisions);
    // 只续推一次：续推的 Run 结束后停止。否则每次询问都续推，限额没有生效时运行不会结束。
    host.ctx
        .on(Listener::<RunContinuationWaterfall>::around(
            move |_, input: RunContinuationInput, _next| {
                let decision = {
                    let mut decisions = decisions_in.lock().unwrap();
                    decisions.push((
                        input.report.outcome.clone(),
                        input.report.stop_reason.clone(),
                    ));
                    if decisions.len() == 1 {
                        RunContinuation::Continue {
                            prompt: Prompt::text("continue"),
                            meta: Default::default(),
                            limits: LoopLimits {
                                max_turns: Some(1),
                                ..Default::default()
                            },
                        }
                    } else {
                        RunContinuation::Stop
                    }
                };
                Box::pin(async move { Ok(decision) })
            },
        ))
        .unwrap();
    let first = submitted(&host, request("s", "start")).await;
    assert_eq!(first.outcome, LoopOutcome::Completed);

    wait_until_idle(&host).await;

    let recorded = decisions.lock().unwrap().clone();
    host.service
        .api
        .shutdown(ShutdownMode::Graceful)
        .await
        .unwrap();
    assert_eq!(recorded.len(), 2, "第一次 Run 和续推的 Run 各询问一次");
    assert_eq!(
        recorded[0].0,
        LoopOutcome::Completed,
        "第一次 Run 不带限额，正常完成"
    );
    assert_eq!(
        recorded[1],
        (LoopOutcome::Stopped, Some(StopReason::MaxTurns)),
        "续推的 Run 按续推决定给出的限额停止"
    );
}

// ---------------------------------------------------------------------------
// 结算三段结构：占位、询问、复核
// ---------------------------------------------------------------------------

/// Runtime 发布事件的记录：事件名加上一条说明，按发布顺序。
type Seen = Arc<Mutex<Vec<(&'static str, String)>>>;

/// 使用受控假 Loop 的 Runtime。
type Runtime = AgentRuntimeController<ControlledFactory>;

/// 记下 Runtime 发布的三类事件：运行结束、对外状态变化、Agent 受理中止。
fn record_runtime_events(ctx: &PluginRunContext) -> Seen {
    let seen: Seen = Arc::default();
    macro_rules! listen {
        ($event:ty, $name:literal, |$payload:ident| $detail:expr) => {{
            let sink = Arc::clone(&seen);
            ctx.on(Listener::<$event>::sync(move |_, envelope| {
                #[allow(unused_variables)]
                let $payload = &envelope.properties;
                sink.lock().unwrap().push(($name, $detail));
                Ok(())
            }))
            .unwrap();
        }};
    }
    listen!(ev::AgentCompletedEvent, "completed", |payload| format!(
        "{:?}|{:?}|{}|{:?}",
        payload.outcome,
        payload.agent_state.status,
        payload.usage.prompt_tokens,
        payload.input_origin
    ));
    listen!(ev::AgentStatusChangedEvent, "status", |payload| format!(
        "{:?}",
        payload.status
    ));
    listen!(ev::AgentAbortingEvent, "aborting", |payload| "aborting"
        .to_owned());
    seen
}

/// 事件记录里的名称，按发布顺序。
fn names(seen: &Seen) -> Vec<&'static str> {
    seen.lock().unwrap().iter().map(|(name, _)| *name).collect()
}

/// 等会话 `s` 的实例回到空闲；一直不空闲时超时失败。
async fn wait_idle(runtime: &Runtime) {
    let handle = runtime
        .get(&"s".into())
        .expect("the session has an instance");
    tokio::time::timeout(std::time::Duration::from_secs(5), handle.wait_idle())
        .await
        .expect("the instance must become idle")
        .unwrap();
}

/// 监听器决定续推时给出的输入：系统来源，不带限额。
fn continuation(prompt: &str) -> RunContinuation {
    let mut meta = std::collections::BTreeMap::new();
    meta.insert("inputPlugin".to_owned(), serde_json::json!("goal"));
    meta.insert("inputKind".to_owned(), serde_json::json!("continuation"));
    RunContinuation::Continue {
        prompt: Prompt::text(prompt),
        meta,
        limits: LoopLimits::default(),
    }
}

/// 一次续推询问里 Runtime 交给监听器的事实。
#[derive(Debug, PartialEq, Eq)]
struct Inquiry {
    run_id: String,
    outcome: LoopOutcome,
    abort_requested: bool,
    queued_inputs: usize,
    input_origin: InputOrigin,
    prompt_tokens: u64,
    /// 监听器给出决定时取消令牌是否已经取消：询问期间用户按了中断就是真。
    cancelled: bool,
}

/// 登记一个续推监听器：每次询问记下 `Inquiry`，决定由 `decide` 给出；
/// `decide` 在异步求值之前先等 `gate` 放行（测试用它把询问停住）。
fn listen_for_continuation(
    ctx: &PluginRunContext,
    gate: Option<Arc<tokio::sync::Notify>>,
    decide: impl Fn(usize) -> RunContinuation + Send + Sync + 'static,
) -> Arc<Mutex<Vec<Inquiry>>> {
    let inquiries: Arc<Mutex<Vec<Inquiry>>> = Arc::default();
    let sink = Arc::clone(&inquiries);
    let gate = gate.map(|gate| Arc::clone(&gate));
    let decide = Arc::new(decide);
    ctx.on(Listener::<RunContinuationWaterfall>::around(
        move |_, input: RunContinuationInput, _next| {
            let sink = Arc::clone(&sink);
            let gate = gate.clone();
            let decide = Arc::clone(&decide);
            Box::pin(async move {
                sink.lock().unwrap().push(Inquiry {
                    run_id: input.run_id.to_string(),
                    outcome: input.report.outcome.clone(),
                    abort_requested: input.abort_requested,
                    queued_inputs: input.queued_inputs,
                    input_origin: input.input_origin.clone(),
                    prompt_tokens: input.report.usage.prompt_tokens,
                    cancelled: false,
                });
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                let index = {
                    let mut sink = sink.lock().unwrap();
                    let inquiry = sink.last_mut().expect("the inquiry was just recorded");
                    inquiry.cancelled = input.cancellation.is_cancelled();
                    sink.len()
                };
                Ok(decide(index))
            })
        },
    ))
    .unwrap();
    inquiries
}

/// 第一次询问续推、之后的询问都停止。
fn continue_once(index: usize) -> RunContinuation {
    if index == 1 {
        continuation("continue the goal")
    } else {
        RunContinuation::Stop
    }
}

/// 让一次 Run 正常结束，报告里带上给定的输入 token 用量。
fn complete_with_usage(driver: Driver, prompt_tokens: u64) {
    let mut report = driver.report();
    report.usage.prompt_tokens = prompt_tokens;
    driver.reply.send(report).unwrap();
}

/// 没有插件监听续推询问时，事件序列与改动前相同：一次运行一条运行结束事件，随后对外状态回到空闲。
#[tokio::test]
async fn without_a_listener_the_event_sequence_is_unchanged() {
    let test_context = support::context_test_context().await;
    let seen = record_runtime_events(&test_context.ctx);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "hi")).await.unwrap();
    complete_with_usage(next_run(&mut calls).await, 3);
    let report = runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id.clone())
        .await
        .unwrap();

    assert_eq!(
        report.outcome,
        SubmissionOutcome::Executed(RunReport {
            run_id: receipt_run_id(&receipt),
            outcome: LoopOutcome::Completed,
            reply: None,
            stop_reason: None,
            turn_count: 0,
            usage: UsageSummary {
                prompt_tokens: 3,
                ..Default::default()
            },
            first_message_id: None,
            safe_exit: true,
            errors: Vec::new(),
        })
    );
    // 取到终态时结算已经完成，事件也已经全部发出。
    // 事件记录在关闭之前核对：关闭本身会让对外状态离开空闲。
    assert_eq!(names(&seen), ["completed", "status"]);
    {
        let events = seen.lock().unwrap();
        assert_eq!(events[0].1, "Completed|Idle|3|User");
        assert_eq!(events[1].1, "Idle");
    }
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 回执里这次输入启动的运行标识。
fn receipt_run_id(receipt: &RunAgentReceipt) -> RunId {
    match &receipt.disposition {
        RunDisposition::Started { run_id } => run_id.clone(),
        RunDisposition::Queued { .. } => panic!("the first input of a session starts a run"),
    }
}

/// 监听器决定续推：以上一次询问给出的输入启动下一次 Run，两次运行之间对外状态不变；
/// 结束事件对每次运行各发一条，带上各自的用量和输入来源。
#[tokio::test]
async fn a_continuation_starts_the_next_run_without_going_idle() {
    let test_context = support::context_test_context().await;
    let seen = record_runtime_events(&test_context.ctx);
    let inquiries = listen_for_continuation(&test_context.ctx, None, continue_once);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "start")).await.unwrap();
    let first_run = receipt_run_id(&receipt);
    let first_submission = receipt.submission_id;
    let first = next_run(&mut calls).await;
    assert_eq!(first.input.origin, InputOrigin::User);
    let first_input = first.input.clone();
    complete_with_usage(first, 3);

    let second = next_run(&mut calls).await;
    let second_input = second.input.clone();
    assert_eq!(second_input.prompt.text, "continue the goal");
    assert_eq!(
        second_input.origin,
        InputOrigin::System {
            plugin: "goal".into(),
            kind: "continuation".into()
        }
    );
    assert_eq!(
        second_input.is_mute,
        Some(true),
        "续推输入由 Runtime 产生，写入会话时必须静音"
    );
    assert_ne!(second_input.run_id, first_run, "续推的运行有新的运行标识");
    assert_ne!(
        second_input.submission_id, first_submission,
        "以及新的提交标识"
    );
    assert!(
        !second_input.cancellation.is_cancelled(),
        "以及新的、尚未取消的取消令牌"
    );
    assert_eq!(
        second_input.is_mute,
        Some(true),
        "续推输入由 Runtime 自己产生，写入会话后必须静音"
    );
    // 第二次运行结束之前对外状态没有变化：两次运行之间没有出现空闲。
    assert_eq!(names(&seen), ["completed"], "只有第一次运行的结束事件");

    complete_with_usage(second, 5);
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(first_submission)
        .await
        .unwrap();
    wait_idle(&runtime).await;

    // 每次运行各一条结束事件。第一条发出时续推的 Run 已经启动，Agent 仍在运行：
    // 两次运行之间对外状态没有变化，最后一次运行结束才回到空闲。
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .map(|(_, detail)| detail.as_str())
            .collect::<Vec<_>>(),
        [
            "Completed|Busy|3|User",
            "Completed|Idle|5|System { plugin: \"goal\", kind: \"continuation\" }",
            "Idle"
        ]
    );
    let inquiries = inquiries.lock().unwrap();
    assert_eq!(inquiries.len(), 2, "每次运行结束各询问一次");
    assert_eq!(inquiries[0].outcome, LoopOutcome::Completed);
    assert_eq!(inquiries[0].prompt_tokens, 3);
    assert_eq!(inquiries[1].prompt_tokens, 5);
    assert_eq!(
        inquiries[0].run_id,
        first_input.run_id.to_string(),
        "第一次询问对应刚结束的用户输入的 Run"
    );
    assert_eq!(
        inquiries[1].run_id,
        second_input.run_id.to_string(),
        "第二次询问对应续推的 Run"
    );
    assert_eq!(
        inquiries[1].input_origin,
        InputOrigin::System {
            plugin: "goal".into(),
            kind: "continuation".into()
        },
        "续推的运行结束时的来源是系统来源"
    );
    drop(inquiries);
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 监听器决定不续推：事件序列与没有监听器时相同，实例回到空闲。
#[tokio::test]
async fn a_stop_decision_settles_like_an_absent_listener() {
    let test_context = support::context_test_context().await;
    let seen = record_runtime_events(&test_context.ctx);
    listen_for_continuation(&test_context.ctx, None, |_| RunContinuation::Stop);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    runtime.run_agent(request("s", "start")).await.unwrap();
    complete_with_usage(next_run(&mut calls).await, 1);
    wait_idle(&runtime).await;
    // 先核对事件再关闭：关闭本身会让对外状态离开空闲。
    assert_eq!(names(&seen), ["completed", "status"]);
    assert!(calls.try_recv().is_err(), "不续推时不会再有运行开始");
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 监听器出错：按不续推处理，实例不留下故障，之后的输入照常执行。
#[tokio::test]
async fn a_failing_listener_stops_the_continuation_without_faulting_the_instance() {
    let test_context = support::context_test_context().await;
    test_context
        .ctx
        .on(Listener::<RunContinuationWaterfall>::around(|_, _, _| {
            Box::pin(async { Err(cordis_plugin_sdk::CallbackError::new("listener failed")) })
        }))
        .unwrap();
    let seen = record_runtime_events(&test_context.ctx);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let first = runtime.run_agent(request("s", "start")).await.unwrap();
    complete_with_usage(next_run(&mut calls).await, 1);
    let settled = runtime
        .get(&"s".into())
        .unwrap()
        .wait(first.submission_id)
        .await
        .unwrap();
    assert!(
        matches!(settled.outcome, SubmissionOutcome::Executed(_)),
        "监听器出错不影响这次 Run 的终态：{:?}",
        settled.outcome
    );
    wait_idle(&runtime).await;
    assert!(calls.try_recv().is_err(), "监听器出错时没有续推");

    // 没有留下故障：下一条输入照常以新的 Run 执行。
    let next = runtime.run_agent(request("s", "next")).await.unwrap();
    assert!(
        matches!(next.disposition, RunDisposition::Started { .. }),
        "实例没有故障时输入直接启动运行：{:?}",
        next.disposition
    );
    next_run(&mut calls).await.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(next.submission_id)
        .await
        .unwrap();
    // 结束后回到空闲；受理下一条输入时转为忙；再次结束后回到空闲。
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .map(|(_, detail)| detail.as_str())
            .collect::<Vec<_>>(),
        [
            "Completed|Idle|1|User",
            "Idle",
            "Busy",
            "Completed|Idle|0|User",
            "Idle"
        ]
    );
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 登记一个停在闸门上的续推监听器，用于把实例稳定地停在询问期间。
///
/// 监听器对第一次询问返回 `decision`，之后的询问都停止；它每一次都先等闸门放行。
/// 返回放行闸门的通知和询问记录。
async fn parked_inquiry(
    ctx: &PluginRunContext,
    decision: RunContinuation,
) -> (Arc<tokio::sync::Notify>, Arc<Mutex<Vec<Inquiry>>>) {
    let release = Arc::new(tokio::sync::Notify::new());
    let inquiries = listen_for_continuation(ctx, Some(Arc::clone(&release)), move |index| {
        if index == 1 {
            decision.clone()
        } else {
            RunContinuation::Stop
        }
    });
    (release, inquiries)
}

/// 等到条件成立；一直不成立时超时失败。
async fn wait_until(what: &'static str, mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// 等到监听器登记了第 `count` 次询问。
async fn wait_for_inquiries(inquiries: &Arc<Mutex<Vec<Inquiry>>>, count: usize) {
    wait_until("the runtime must ask about continuing", || {
        inquiries.lock().unwrap().len() >= count
    })
    .await;
}

/// 询问期间没有 Loop 在运行：查询和状态订阅给出的 Loop 状态都是空闲，Agent 保持运行态，对外保持忙。
#[tokio::test]
async fn during_the_inquiry_the_loop_is_reported_as_idle() {
    let test_context = support::context_test_context().await;
    let (release, inquiries) =
        parked_inquiry(&test_context.ctx, continuation("continue the goal")).await;
    let seen = record_runtime_events(&test_context.ctx);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    runtime.run_agent(request("s", "work")).await.unwrap();
    complete_with_usage(next_run(&mut calls).await, 1);
    wait_for_inquiries(&inquiries, 1).await;
    let handle = runtime.get(&"s".into()).unwrap();
    let mut states = handle.subscribe_state();

    // 询问还在进行：Loop 已经返回，实例里没有正在运行的 Loop。
    let queried = handle.status().agent_state;
    assert_eq!(
        queried.loop_status,
        LoopStatus::Idle,
        "查询给出的 Loop 状态必须是空闲：此时没有 Loop 在运行"
    );
    assert_eq!(queried.agent_status, AgentStatus::Running);
    assert_eq!(queried.status, VisibilityStatus::Busy, "询问期间对外保持忙");
    let subscribed = states.borrow_and_update().clone();
    assert_eq!(
        subscribed.loop_status,
        LoopStatus::Idle,
        "状态订阅给出的 Loop 状态必须是空闲"
    );
    assert_eq!(subscribed.agent_status, AgentStatus::Running);
    assert_eq!(subscribed.status, VisibilityStatus::Busy);
    // 运行结束的事件在询问返回之后才发布；占位开始本身不发布任何事件。
    assert!(names(&seen).is_empty(), "{:?}", names(&seen));

    release.notify_one();
    // 续推被采纳：新的 Run 开始，Loop 重新报告为运行中。
    let second = next_run(&mut calls).await;
    let running = handle.status().agent_state;
    assert_eq!(running.loop_status, LoopStatus::Running);
    assert_eq!(running.agent_status, AgentStatus::Running);
    assert_eq!(
        names(&seen),
        ["completed"],
        "第一次 Run 的结束事件在询问返回后发布，续推衔接时不发布对外状态变化"
    );
    second.complete();
    wait_for_inquiries(&inquiries, 2).await;
    release.notify_one();
    wait_idle(&runtime).await;
    let idle = handle.status().agent_state;
    assert_eq!(idle.loop_status, LoopStatus::Idle);
    assert_eq!(idle.agent_status, AgentStatus::Idle);
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// Loop 在交出报告之前就已经回到空闲，并且在结算之前被一次查询采样到：这次 Run 仍然得到续推询问，
/// 事件序列与 Loop 仍在运行时结束的 Run 相同。
///
/// 真实的 Loop 句柄在 `run()` 返回之前就把自己的状态置为空闲；状态查询（`status()`、`list()`）
/// 采样到它时，这次 Run 还在活动槽位里、还没有结算。查询不能把这个空闲写回状态机：结算之前
/// 这次 Run 仍然是活动的，把空闲提前写回会让结算跳过经状态机结束 Loop 的那一步，丢掉回到空闲的
/// 对外状态变化事件，也不再询问插件是否续推。
#[tokio::test]
async fn a_run_whose_loop_reports_idle_before_settlement_is_still_asked_about() {
    let test_context = support::context_test_context().await;
    let inquiries = listen_for_continuation(&test_context.ctx, None, |_| RunContinuation::Stop);
    let seen = record_runtime_events(&test_context.ctx);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "work")).await.unwrap();
    let work_run = receipt_run_id(&receipt);
    let driver = next_run(&mut calls).await;
    let handle = runtime.get(&"s".into()).unwrap();

    // 句柄已经回到空闲；这次查询发生在结算之前。
    driver.idle.store(true, std::sync::atomic::Ordering::SeqCst);
    let sampled = handle.status().agent_state;
    assert_eq!(sampled.agent_status, AgentStatus::Running);
    assert_eq!(
        sampled.status,
        VisibilityStatus::Busy,
        "Run 结算之前对外保持忙"
    );
    // 查询返回的 Loop 状态仍是运行中：采样到的空闲没有写回状态机，也没有随这次返回值给出。
    assert_eq!(
        sampled.loop_status,
        LoopStatus::Running,
        "the sampled idle is not written back while the run still holds the active slot"
    );
    // 然后这次 Run 才交出报告。
    driver.complete();

    wait_idle(&runtime).await;
    let after = handle.status().agent_state;
    assert_eq!(after.loop_status, LoopStatus::Idle);
    assert_eq!(after.agent_status, AgentStatus::Idle);
    assert_eq!(after.status, VisibilityStatus::Idle);
    let settled = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        handle.wait(receipt.submission_id),
    )
    .await
    .expect("the instance must still be usable")
    .unwrap();
    assert!(
        matches!(
            settled.outcome,
            SubmissionOutcome::Executed(ref run) if run.run_id == work_run
        ),
        "这次 Run 照常结算：{:?}",
        settled.outcome
    );
    // 先核对事件再关闭：关闭本身会让对外状态离开空闲。
    let recorded = names(&seen);
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
    assert_eq!(
        recorded,
        ["completed", "status"],
        "运行结束事件之后，对外状态回到空闲的变化照常发布"
    );
    {
        let events = seen.lock().unwrap();
        assert_eq!(events[0].1, "Completed|Idle|0|User");
        assert_eq!(events[1].1, "Idle");
    }
    let inquiries = inquiries.lock().unwrap();
    assert_eq!(
        inquiries.len(),
        1,
        "结算之前采样的空闲不算 Loop 已结束：这次 Run 仍然得到询问"
    );
    assert_eq!(inquiries[0].run_id, work_run.to_string());
    assert!(!inquiries[0].abort_requested);
}

/// 同样的竞争发生在没有续推监听器的部署里：结算之前查询采样到 Loop 已回到空闲，事件序列仍与
/// 正常结束的 Run 相同（对照 `without_a_listener_the_event_sequence_is_unchanged`）。
#[tokio::test]
async fn without_a_listener_an_idle_sample_before_settlement_keeps_the_event_sequence() {
    let test_context = support::context_test_context().await;
    let seen = record_runtime_events(&test_context.ctx);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "hi")).await.unwrap();
    let driver = next_run(&mut calls).await;
    let handle = runtime.get(&"s".into()).unwrap();

    // 句柄已经回到空闲，Run 还没有交出报告：这一刻的查询采样到空闲。
    driver.idle.store(true, std::sync::atomic::Ordering::SeqCst);
    handle.status();
    complete_with_usage(driver, 3);
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id.clone())
        .await
        .unwrap();

    // 取到终态时结算已经完成，事件也已经全部发出。
    // 事件记录在关闭之前核对：关闭本身会让对外状态离开空闲。
    assert_eq!(
        names(&seen),
        ["completed", "status"],
        "订阅对外状态的调用方仍然收到回到空闲的通知"
    );
    {
        let events = seen.lock().unwrap();
        assert_eq!(events[0].1, "Completed|Idle|3|User");
        assert_eq!(events[1].1, "Idle");
    }
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// Run 结算之后活动槽位已经清空：查询照常报告 Loop 空闲，不需要 Loop 句柄。
#[tokio::test]
async fn after_the_run_is_settled_a_query_reports_an_idle_loop() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "work")).await.unwrap();
    let handle = runtime.get(&"s".into()).unwrap();
    next_run(&mut calls).await.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    wait_idle(&runtime).await;

    // 实例空闲：没有活动 Run，查询仍然给出完整的 Loop 状态。
    let idle = handle.status().agent_state;
    assert_eq!(idle.loop_status, LoopStatus::Idle);
    assert_eq!(idle.agent_status, AgentStatus::Idle);
    assert_eq!(idle.status, VisibilityStatus::Idle);
    let listed = runtime.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].agent_state, idle,
        "`list` 与 `status` 给出同一个状态"
    );
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 修复没有阻止写回本身：Run 还在活动槽位里时，查询采样到的中断中仍然进入返回的状态。
#[tokio::test]
async fn an_interrupting_sample_is_still_written_back_while_the_run_is_active() {
    let test_context = support::context_test_context().await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "work")).await.unwrap();
    let driver = next_run(&mut calls).await;
    let handle = runtime.get(&"s".into()).unwrap();

    driver
        .interrupting
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let sampled = handle.status().agent_state;
    assert_eq!(
        sampled.loop_status,
        LoopStatus::Interrupting,
        "采样到的中断中仍然写回状态机"
    );
    assert_eq!(sampled.agent_status, AgentStatus::Running);
    // 之后的查询读到的也是中断中，说明它留在了状态机里，而不只是出现在上一次的返回值里。
    let listed = runtime.list().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].agent_state.loop_status, LoopStatus::Interrupting);
    driver.complete();
    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
    assert!(calls.try_recv().is_err(), "没有启动新的运行");
}

/// Loop 状态仍是运行中时结束的 Run 照常得到询问：进入占位的条件不会把正常路径挡掉。
#[tokio::test]
async fn a_run_whose_loop_is_still_running_when_settled_is_asked_about() {
    let test_context = support::context_test_context().await;
    let inquiries = listen_for_continuation(&test_context.ctx, None, |_| RunContinuation::Stop);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "work")).await.unwrap();
    let work_run = receipt_run_id(&receipt);
    let driver = next_run(&mut calls).await;
    let handle = runtime.get(&"s".into()).unwrap();
    // 结算之前也查询一次：Loop 仍在运行，采样到的是运行中。
    let sampled = handle.status().agent_state;
    assert_eq!(sampled.loop_status, LoopStatus::Running);
    driver.complete();

    runtime
        .get(&"s".into())
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();
    wait_idle(&runtime).await;
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
    let inquiries = inquiries.lock().unwrap();
    assert_eq!(inquiries.len(), 1, "Loop 仍在运行时结束的 Run 照常得到询问");
    assert_eq!(inquiries[0].run_id, work_run.to_string());
    assert!(!inquiries[0].abort_requested);
}

/// 询问期间用户按中断：返回已受理，Agent 保持运行态，不经过状态机；续推被放弃，实例随后回到空闲。
#[tokio::test]
async fn abort_during_the_inquiry_is_accepted_and_stops_the_continuation() {
    let test_context = support::context_test_context().await;
    let (release, inquiries) =
        parked_inquiry(&test_context.ctx, continuation("must not run")).await;
    let seen = record_runtime_events(&test_context.ctx);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime.run_agent(request("s", "work")).await.unwrap();
    let work_run = receipt_run_id(&receipt);
    complete_with_usage(next_run(&mut calls).await, 1);
    wait_for_inquiries(&inquiries, 1).await;
    let handle = runtime.get(&"s".into()).unwrap();
    assert_eq!(
        handle.status().agent_state.status,
        VisibilityStatus::Busy,
        "询问期间对外保持忙"
    );
    assert_eq!(
        handle.status().agent_state.agent_status,
        AgentStatus::Running
    );
    let settled = handle.wait(receipt.submission_id).await.unwrap();
    assert_eq!(
        settled.outcome,
        SubmissionOutcome::Executed(RunReport {
            run_id: work_run.clone(),
            outcome: LoopOutcome::Completed,
            reply: None,
            stop_reason: None,
            turn_count: 0,
            usage: UsageSummary {
                prompt_tokens: 1,
                ..Default::default()
            },
            first_message_id: None,
            safe_exit: true,
            errors: Vec::new(),
        }),
        "刚结束的那条输入在询问期间已经可以取到终态"
    );

    let abort = tokio::time::timeout(std::time::Duration::from_secs(5), handle.abort())
        .await
        .expect("abort must not wait for the inquiry")
        .unwrap();
    assert_eq!(abort.disposition, AbortDisposition::Accepted);
    assert_eq!(abort.run_id, Some(work_run));
    let after = handle.status();
    assert_eq!(
        after.agent_state.agent_status,
        AgentStatus::Running,
        "占位期间的中止不经过状态机"
    );
    assert_eq!(after.agent_state.status, VisibilityStatus::Busy);
    release.notify_one();

    wait_idle(&runtime).await;
    assert!(
        calls.try_recv().is_err(),
        "the continuation must not start after an abort"
    );
    // 先核对事件再关闭：关闭本身会让对外状态离开空闲。
    assert_eq!(
        names(&seen),
        ["completed", "status"],
        "中止不发布 agent.aborting"
    );
    {
        let inquiries = inquiries.lock().unwrap();
        assert_eq!(inquiries.len(), 1);
        assert!(
            inquiries[0].cancelled,
            "监听器在询问期间就能看到取消令牌已经取消"
        );
    }
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 询问期间用户提交输入：输入入队；续推被放弃，用户的输入作为下一次 Run 执行；
/// 两次 Run 之间对外状态没有变化。
#[tokio::test]
async fn an_input_submitted_during_the_inquiry_replaces_the_continuation() {
    let test_context = support::context_test_context().await;
    let (release, inquiries) =
        parked_inquiry(&test_context.ctx, continuation("must not run")).await;
    let seen = record_runtime_events(&test_context.ctx);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    runtime.run_agent(request("s", "first")).await.unwrap();
    next_run(&mut calls).await.complete();
    wait_for_inquiries(&inquiries, 1).await;

    let queued = runtime.run_agent(request("s", "second")).await.unwrap();
    assert_eq!(
        queued.disposition,
        RunDisposition::Queued { position: 1 },
        "占位期间提交的输入入队，不启动新的 Run"
    );
    assert_eq!(
        inquiries.lock().unwrap()[0].queued_inputs,
        0,
        "询问时队列还是空的"
    );
    release.notify_one();

    let second = next_run(&mut calls).await;
    let second_run = second.input.run_id.clone();
    assert_eq!(second.input.prompt.text, "second");
    assert_eq!(second.input.origin, InputOrigin::User, "执行的是用户的输入");
    assert_eq!(names(&seen), ["completed"], "两次 Run 之间没有对外状态变化");
    second.complete();
    // 用户的输入执行完后重新得到询问机会；这一次决定不续推。
    wait_for_inquiries(&inquiries, 2).await;
    release.notify_one();

    wait_idle(&runtime).await;
    assert_eq!(
        names(&seen),
        ["completed", "completed", "status"],
        "随后回到空闲"
    );
    let handle = runtime.get(&"s".into()).unwrap();
    assert_eq!(
        handle.wait(queued.submission_id).await.unwrap().run_id,
        Some(second_run.clone()),
        "占位期间提交的输入作为下一次 Run 执行，终态带那次 Run 的标识"
    );
    {
        let inquiries = inquiries.lock().unwrap();
        assert_eq!(inquiries.len(), 2, "用户的输入执行完后重新得到询问机会");
        assert_eq!(
            inquiries[1].run_id,
            second_run.to_string(),
            "第二次询问对应用户输入的那次 Run"
        );
    }
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 询问期间开始关闭：续推被放弃，关闭照常完成。
#[tokio::test]
async fn a_shutdown_during_the_inquiry_abandons_the_continuation() {
    let test_context = support::context_test_context().await;
    let (release, inquiries) =
        parked_inquiry(&test_context.ctx, continuation("must not run")).await;
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let runtime = Arc::new(runtime);
    runtime.run_agent(request("s", "work")).await.unwrap();
    next_run(&mut calls).await.complete();
    wait_for_inquiries(&inquiries, 1).await;

    // 关闭先关闭受理门禁，再等 worker 退出；worker 停在询问上，所以先发起关闭、后放行询问。
    let closing = {
        let runtime = Arc::clone(&runtime);
        tokio::spawn(async move { runtime.shutdown(ShutdownMode::Graceful).await })
    };
    wait_until("the instance must start closing", || {
        runtime.get(&"s".into()).is_some_and(|handle| {
            matches!(
                handle.wait_idle().now_or_never(),
                Some(Err(AgentError::Closing))
            )
        })
    })
    .await;
    release.notify_one();

    tokio::time::timeout(std::time::Duration::from_secs(5), closing)
        .await
        .expect("shutdown must complete once the inquiry ends")
        .unwrap()
        .unwrap();
    assert!(
        calls.try_recv().is_err(),
        "the continuation must not start while closing"
    );
    assert_eq!(inquiries.lock().unwrap().len(), 1);
}

/// Loop 创建失败：没有可以交给插件的 Loop 报告，不发布续推询问。
#[tokio::test]
async fn a_failed_loop_create_is_not_asked_about_continuing() {
    let test_context = support::context_test_context().await;
    let inquiries =
        listen_for_continuation(&test_context.ctx, None, |_| continuation("must not run"));
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    let receipt = runtime
        .run_agent(request("s", "create-fails"))
        .await
        .unwrap();
    assert!(calls.try_recv().is_err(), "创建失败时 Loop 不会运行");
    let handle = runtime.get(&"s".into()).unwrap();
    let report = handle.wait(receipt.submission_id).await.unwrap();
    assert_eq!(
        report.outcome,
        SubmissionOutcome::NotProcessed(NotProcessedReason::StartFailed)
    );
    assert!(
        inquiries.lock().unwrap().is_empty(),
        "没有 Loop 报告时不询问"
    );
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 本次 Run 在执行期间被用户中断：仍然发布续推询问，输入里的中止标记为真。
#[tokio::test]
async fn a_run_aborted_while_executing_is_asked_about_with_the_abort_flag() {
    let test_context = support::context_test_context().await;
    let inquiries = listen_for_continuation(&test_context.ctx, None, |_| RunContinuation::Stop);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    runtime.run_agent(request("s", "work")).await.unwrap();
    let driver = next_run(&mut calls).await;
    let handle = runtime.get(&"s".into()).unwrap();
    handle.abort().await.unwrap();
    driver.complete();

    wait_idle(&runtime).await;
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
    let inquiries = inquiries.lock().unwrap();
    assert_eq!(inquiries.len(), 1, "被中断的 Run 同样发布询问");
    assert!(inquiries[0].abort_requested);
}

/// 排队队列非空：不进入占位、不发布询问，排队输入优先执行。
#[tokio::test]
async fn a_queued_input_prevents_the_inquiry() {
    let test_context = support::context_test_context().await;
    let seen = record_runtime_events(&test_context.ctx);
    let inquiries = listen_for_continuation(&test_context.ctx, None, |_| RunContinuation::Stop);
    let (runtime, mut calls) = controlled(&test_context, RuntimeConfig::default());
    runtime.run_agent(request("s", "first")).await.unwrap();
    let first = next_run(&mut calls).await;
    let queued = runtime.run_agent(request("s", "second")).await.unwrap();
    assert!(matches!(queued.disposition, RunDisposition::Queued { .. }));

    first.complete();
    let second = next_run(&mut calls).await;
    let second_run = second.input.run_id.clone();
    assert_eq!(second.input.prompt.text, "second", "排队输入优先于续推");
    assert_eq!(inquiries.lock().unwrap().len(), 0, "有排队输入时不询问");
    assert_eq!(names(&seen), ["completed"], "两次 Run 之间没有对外状态变化");
    second.complete();
    wait_idle(&runtime).await;
    assert_eq!(names(&seen), ["completed", "completed", "status"]);
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
    let inquiries = inquiries.lock().unwrap();
    assert_eq!(inquiries.len(), 1, "排队输入执行完才得到询问机会");
    assert_eq!(
        inquiries[0].run_id,
        second_run.to_string(),
        "询问对应排队输入的那次 Run"
    );
}
