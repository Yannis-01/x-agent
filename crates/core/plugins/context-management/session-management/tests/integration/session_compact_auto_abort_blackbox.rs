//! compact-auto 的黑盒验证：真实 agent-runtime、会话、上下文、compact 与 compact-auto，
//! 只有模型和压缩引擎是替身。验证 agent-runtime 的 abort 接口能打断 Loop 正在等待的
//! 自动压缩，且被打断的会话之后仍能正常压缩。

use crate::support;

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime_contracts::execution_and_scheduling::{
    AbortDisposition, AgentOptions, LoopOutcome, Prompt, RunAgentReceipt, RunAgentRequest,
    SubmissionOutcome, SubmissionReport,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::codeagent::compact_auto::config::AutoCompactConfig;
use codeagent_plugin_session_management::codeagent::context_token_meter::ContextTokenMeter;
use codeagent_plugin_session_management::plugin::codeagent::compact::CompactPlugin;
use codeagent_plugin_session_management::plugin::codeagent::compact_auto::CompactAutoPlugin;
use codeagent_plugin_session_state::SessionStatePlugin;
use context_management_contracts::BoxFuture;
use context_management_contracts::context::RequestContext;
use context_management_contracts::session::{Message, MessageExt, MessageId};
use context_management_contracts::session_management::compact::{
    CompactDirection, CompactEngine, CompactError, CompactionEndReason, CompactionEnded,
};
use context_management_contracts::session_management::service::compact::{
    CompactService, CompactionEndedEvent,
};
use cordis_plugin_sdk::sdk::PropertyContextExt;
use cordis_plugin_sdk::{Listener, ListenerOptions, PluginRunContext, ResourceError};
use core_contracts::SessionId;

use support::loop_model::{AdapterCallLog, mount_recording_model};
use support::real_process::{
    Process, append, boot, create_session, first_request_labels, mount, run_turn,
};

const SESSION_ID: &str = "5a4b3c2d-1e0f-6789-9abc-def012345678";
/// 每条历史消息的正文。
const HISTORY_TEXT: &str =
    "the user asked about the build failure and the assistant walked through the logs ";
/// 引擎给出的摘要：主流程把它写成会话里的摘要消息。
const SUMMARY: &str = "<summary>condensed history</summary>";
/// 阈值覆写用的三个进程级环境变量。
const OVERRIDE_VARS: [&str; 3] = [
    "CODEAGENT3_AUTOCOMPACT_PCT_OVERRIDE",
    "CODEAGENT3_AUTO_COMPACT_WINDOW",
    "CODEAGENT3_BLOCKING_LIMIT_OVERRIDE",
];

/// 把自动压缩阈值压到 1 个 token 的进程级覆写：比例取下限 50%、窗口按 2 计，任何非空会话
/// 都会触发；阻塞上限单独抬高，避免走到阻塞分支。compact-auto 每轮判定都重读环境变量，
/// 所以覆写必须走环境变量而不是插件配置。守卫析构时清除，避免泄漏给其他用例。
struct ThresholdOverride;

impl ThresholdOverride {
    fn install() -> Self {
        // 调用方已持有 `support::env_lock`，环境变量的读写与其他环境用例串行。
        unsafe {
            std::env::set_var(OVERRIDE_VARS[0], "50");
            std::env::set_var(OVERRIDE_VARS[1], "2");
            std::env::set_var(OVERRIDE_VARS[2], "1000000");
        }
        Self
    }
}

impl Drop for ThresholdOverride {
    fn drop(&mut self) {
        for name in OVERRIDE_VARS {
            unsafe { std::env::remove_var(name) };
        }
    }
}

/// 停在摘要生成里的引擎：进入时通知用例，第一次请求一直等到用例放行，之后的请求直接给出摘要。
struct HoldingEngine {
    entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

impl CompactEngine for HoldingEngine {
    fn compact<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _request: &'a RequestContext,
        _instructions: Option<String>,
        _direction: Option<CompactDirection>,
        _message_id: Option<MessageId>,
    ) -> BoxFuture<
        'a,
        Result<
            context_management_contracts::session_management::compact::CompactSummary,
            CompactError,
        >,
    > {
        if let Some(entered) = self.entered.lock().unwrap().take() {
            let _ = entered.send(());
        }
        let release = self.release.lock().unwrap().take();
        Box::pin(async move {
            if let Some(release) = release {
                let _ = release.await;
            }
            Ok(SUMMARY.to_owned().into())
        })
    }
}

/// 开启自动压缩的插件配置；阈值覆写由环境变量给出。
fn auto_enabled() -> AutoCompactConfig {
    AutoCompactConfig {
        auto_enabled: true,
        disabled: false,
        ..AutoCompactConfig::default()
    }
}

/// 已发布的 compact 服务；compact 插件因后挂载的服务换代理次时会短暂缺席。
fn published_compact_service(process: &Process) -> Option<Arc<CompactService>> {
    process
        .root
        .reflect()
        .get::<CompactService>(cordis_plugin_sdk::ServiceVisibility::Published)
        .ok()
        .flatten()
}

/// 挂上真实插件栈：token 计量、compact、compact-auto、模型与 agent-runtime。引擎在栈稳定后
/// 登记：后挂载的服务会让 compact 插件换代理次，先登记的引擎随之丢弃。
async fn boot_stack(
    home: &std::path::Path,
    entered: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
    ended: Arc<Mutex<Vec<CompactionEnded>>>,
    calls: &AdapterCallLog,
) -> Process {
    let mut process = boot(home, None).await;
    mount(&mut process, ContextTokenMeter::new(), ()).await;
    mount(&mut process, CompactPlugin, ()).await;
    mount_ended_recorder(&process.root, ended).await;
    mount(&mut process, CompactAutoPlugin, auto_enabled()).await;
    mount(&mut process, SessionStatePlugin, ()).await;
    mount_recording_model(&process.root, calls).await;
    mount(&mut process, AgentRuntimePlugin, None).await;
    process.assert_started();
    let compact = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(compact) = published_compact_service(&process) {
                break compact;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the compact service is published once the stack settles");
    compact
        .api
        .register_engine(Box::new(HoldingEngine {
            entered: Mutex::new(Some(entered)),
            release: Mutex::new(Some(release)),
        }))
        .expect("the engine is registered");
    process
}

/// 记录发布出来的 `compaction/ended`。
async fn mount_ended_recorder(
    root: &cordis_plugin_sdk::Context,
    ended: Arc<Mutex<Vec<CompactionEnded>>>,
) {
    root.plugin(
        cordis_plugin_sdk::sdk::FunctionPlugin::new(
            "test.compaction.ended",
            move |run: PluginRunContext, _: Arc<()>| {
                let ended = Arc::clone(&ended);
                async move {
                    run.on(Listener::<CompactionEndedEvent>::observer(move |_, args| {
                        ended.lock().unwrap().push(args.properties);
                        async { Ok(()) }
                    })
                    .options(ListenerOptions::global()))?;
                    Ok::<_, ResourceError>(())
                }
            },
        ),
        (),
    )
    .await
    .unwrap();
}

/// 读取会话里的消息。
fn session_messages(process: &Process, session_id: &SessionId) -> Vec<Message> {
    process
        .sessions()
        .api
        .get_session_messages(session_id, None)
        .expect("the session is readable")
        .messages
}

/// 等 Run 结束并返回它的结算报告；超时视为 Run 卡在了它等待的压缩上。
async fn settle(
    runtime: &Arc<AgentRuntimeService>,
    session_id: &SessionId,
    receipt: &RunAgentReceipt,
) -> SubmissionReport {
    tokio::time::timeout(
        Duration::from_secs(5),
        runtime
            .api
            .wait_submission(session_id, &receipt.submission_id),
    )
    .await
    .expect("the run settles without waiting for the compaction engine")
    .expect("the run finishes")
}

/// 读取已发布的 `compaction/ended` 及其收尾原因。
fn ended_reasons(ended: &Mutex<Vec<CompactionEnded>>) -> Vec<CompactionEndReason> {
    ended
        .lock()
        .unwrap()
        .iter()
        .map(|ended| ended.reason)
        .collect()
}

#[tokio::test]
async fn aborting_the_run_interrupts_the_auto_compaction_the_loop_waits_on() {
    let _env = support::env_lock::env_lock();
    let _override = ThresholdOverride::install();
    let home = tempfile::tempdir().unwrap();
    let workspace = home.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let session_id = SessionId::from(SESSION_ID);
    let calls = AdapterCallLog::default();
    let ended = Arc::new(Mutex::new(Vec::new()));
    let (entered, reached_engine) = tokio::sync::oneshot::channel::<()>();
    // 用例始终不放行：被中止的压缩不能靠引擎返回来结束。
    let (_release, released) = tokio::sync::oneshot::channel::<()>();
    let process = boot_stack(home.path(), entered, released, Arc::clone(&ended), &calls).await;
    create_session(&process, &session_id, &workspace).await;
    append(
        &process,
        &session_id,
        support::user_message("m1", HISTORY_TEXT),
    )
    .await;
    append(
        &process,
        &session_id,
        support::assistant_message("m2", HISTORY_TEXT),
    )
    .await;

    // Run 停在轮次开始：自动压缩进入引擎并等在那里，模型请求还没有发出。
    let runtime = process
        .root
        .service_snapshot::<AgentRuntimeService>()
        .expect("the agent runtime publishes its service");
    let receipt = runtime
        .api
        .run_agent(RunAgentRequest::new(
            session_id.clone(),
            Prompt::text("hello"),
            AgentOptions::new("a".into(), "assistant"),
        ))
        .await
        .expect("the run is accepted");
    tokio::time::timeout(Duration::from_secs(5), reached_engine)
        .await
        .expect("the auto compaction should reach the engine")
        .unwrap();
    assert!(
        calls.lock().unwrap().is_empty(),
        "no model request is sent while the turn start waits for the compaction"
    );

    // 用户中止：走 agent-runtime 的 abort 接口。Run 随即以被中断结束，引擎始终没有放行。
    let abort = runtime
        .api
        .abort(&session_id)
        .await
        .expect("the abort request is handled");
    assert_eq!(abort.disposition, AbortDisposition::Accepted);
    let report = settle(&runtime, &session_id, &receipt).await;
    assert!(
        matches!(
            report.outcome,
            SubmissionOutcome::Executed(ref run) if run.outcome == LoopOutcome::Interrupted
        ),
        "the interrupted run settles as interrupted: {report:?}"
    );
    assert!(report.abort_requested, "{report:?}");

    // 中止的压缩以 Aborted 收尾，没有改写会话：既没有压缩边界，也没有摘要。
    assert_eq!(ended_reasons(&ended), [CompactionEndReason::Aborted]);
    let messages = session_messages(&process, &session_id);
    assert!(
        messages
            .iter()
            .all(|message| !matches!(message, Message::CompactBoundary(_))),
        "an aborted compaction must not write a boundary: {messages:?}"
    );
    assert!(
        messages.iter().all(|message| {
            message.conversation().is_none_or(|conversation| {
                !format!("{:?}", conversation.content).contains("condensed history")
            })
        }),
        "an aborted compaction must not write the summary: {messages:?}"
    );

    // 同一会话的下一个 Run 照常自动压缩：引擎这一次直接给出摘要，随后的模型请求不再带被摘要的历史。
    run_turn(&process, &session_id, "next").await;
    assert_eq!(
        ended_reasons(&ended),
        [CompactionEndReason::Aborted, CompactionEndReason::Auto]
    );
    let labels = first_request_labels(&calls);
    assert!(
        labels[0].starts_with("user:Compact summary"),
        "the next request starts with the summary: {labels:?}"
    );
    assert!(
        !labels
            .iter()
            .any(|label| label.contains("walked through the logs")),
        "the summarized history leaves the request: {labels:?}"
    );
    process.shutdown().await;
}
