//! PR-7 双读核对集成测试：同一输入分别经 v2 真实 Runtime 与 kernel 真实适配执行，
//! 比较身份／结果／终态一致性并产出双读报告。不驱动公开执行入口。
//!
//! v2 侧：真实 AgentRuntimePlugin＋脚本模型（TestModel）＋最小上下文服务。
//! kernel 侧：PR-7 宿主适配 facade＋真实四端口装配＋脚本 ModelPort。

#[path = "support/agent_context.rs"]
mod agent_context;
#[path = "support/agent_model.rs"]
mod agent_model;
#[path = "support/kernel_assembly.rs"]
mod kernel_assembly;

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{RunState, RunTerminal};
use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RunAgentRequest, RunDisposition, SubmissionOutcome, VisibilityStatus,
};
use agent_runtime_contracts::services::AgentRuntimeService;
use codeagent_plugin_agent_kernel::digest;
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use codeagent_plugin_plugin_framework::BuiltinRuntime;
use codeagent_plugin_session_management::{
    codeagent::{
        session::config::SessionConfig, session_meta::SessionMetaConfig, transcript::Transcript,
        transcript_jsonl::JsonlStoreConfig,
    },
    plugin::codeagent::{
        session::SessionPlugin, session_meta::SessionMetaPlugin, transcript_jsonl::TranscriptJsonl,
    },
};
use context_management_contracts::context::service::ContextService;
use context_management_contracts::session::CreateSessionParams;
use context_management_contracts::session::service::{SessionMetaService, SessionService};
use context_management_contracts::transcript::service::TranscriptService;
use cordis_rs::{PluginRunContext, Service, sdk::FunctionPlugin};
use core_bootstrap::dual_read::{
    self, DualReadInput, DualReadReport, KernelRunProjection, LegacyRunProjection,
};
use core_bootstrap::host_adapter::{HostPromptDisposition, IdentityLink};
use core_contracts::agent_kernel::RunId;
use core_contracts::{PluginId, SessionId};
use futures_util::StreamExt;
use kernel_assembly::{KernelAssembly, binding_facts, text_round};
use model_access_contracts::LlmRuntimeService;

/// v2 侧一次真实执行后的只读投影与观测身份。
struct V2Run {
    projection: LegacyRunProjection,
    run_id: String,
}

/// 两侧共用的同一逻辑输入：模型路由与脚本 ModelPort 的固定路由一致。
fn same_request(session: &str, input: &str) -> RunAgentRequest {
    let mut options = AgentOptions::new(session.into(), "assistant");
    options.presenter.model = Some(
        agent_runtime_contracts::execution_and_scheduling::ModelRef::new("script", "script-model"),
    );
    RunAgentRequest::new(SessionId::new(session), Prompt::text(input), options)
}

/// 以脚本模型驱动真实 v2 Runtime 执行同一输入，返回只读投影。
///
/// v2 Runtime require 会话服务：按真实会话栈装配（Transcript＋Jsonl 后端＋
/// SessionMeta＋Session），上下文用最小测试插件，模型用脚本 TestModel。
async fn run_v2(session: &str, input: &str, reply: &str) -> V2Run {
    let directory = tempfile::tempdir().expect("tempdir");
    let config_home = directory.path().join("config");
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).expect("workspace dir");
    let mut builtin = BuiltinRuntime::new();
    builtin
        .mount_service::<_, TranscriptService>(Transcript::new(), ())
        .await
        .expect("mount transcript");
    let backend = builtin
        .context()
        .plugin(TranscriptJsonl, JsonlStoreConfig::new(config_home.clone()))
        .await
        .expect("mount transcript backend");
    backend.ready().await.expect("transcript backend ready");
    builtin
        .mount_service::<_, SessionMetaService>(
            SessionMetaPlugin,
            SessionMetaConfig {
                config_home: Some(config_home.clone()),
                ..Default::default()
            },
        )
        .await
        .expect("mount session meta");
    builtin
        .mount_service::<_, SessionService>(
            SessionPlugin,
            SessionConfig {
                config_home,
                brand: "fixture".into(),
            },
        )
        .await
        .expect("mount session");
    builtin
        .mount_service::<_, ContextService>(agent_context::TestContextPlugin, ())
        .await
        .expect("mount context");
    let scripted = reply.to_owned();
    builtin
        .mount_service::<_, LlmRuntimeService>(
            FunctionPlugin::new(
                LlmRuntimeService::NAME,
                |ctx: PluginRunContext, service: Arc<LlmRuntimeService>| async move {
                    ctx.provide(service).expect("provide model");
                    Ok::<_, Infallible>(())
                },
            ),
            LlmRuntimeService::new(agent_model::TestModel(move |_call| {
                futures_util::stream::iter([agent_model::text_reply(scripted.clone())]).boxed()
            })),
        )
        .await
        .expect("mount model");
    builtin
        .mount_service::<_, session_state_contracts::SessionStateService>(
            codeagent_plugin_session_state::SessionStatePlugin,
            (),
        )
        .await
        .unwrap();
    let runtime = builtin
        .mount_service::<_, AgentRuntimeService>(AgentRuntimePlugin, None)
        .await
        .expect("mount v2 runtime");

    let session_id = SessionId::new(session);
    // v2 受理前提：会话已经会话服务创建（与 headless 公开路径一致）。
    let sessions = builtin
        .service::<SessionService>()
        .expect("session service");
    sessions
        .api
        .create_session(CreateSessionParams {
            session_id: Some(session_id.clone()),
            cwd: Some(workspace.clone()),
            ..Default::default()
        })
        .await
        .expect("create session");
    let receipt = runtime
        .api
        .run_agent(same_request(session, input))
        .await
        .expect("v2 accepts");
    let RunDisposition::Started { run_id: started } = receipt.disposition else {
        panic!("idle v2 prompt must start immediately");
    };
    let report = runtime
        .api
        .wait_submission(&session_id, &receipt.submission_id)
        .await
        .expect("v2 settles");
    assert_eq!(report.run_id.as_ref(), Some(&started));
    let run_id = started.to_string();
    let SubmissionOutcome::Executed(run) = report.outcome else {
        panic!("v2 input must execute: {:?}", report.outcome);
    };
    if run.outcome != agent_runtime_contracts::execution_and_scheduling::LoopOutcome::Completed {
        panic!(
            "v2 run ended {:?}: errors={:?} stop={:?} report_errors={:?}",
            run.outcome, run.errors, run.stop_reason, report.errors
        );
    }
    let snapshot = runtime.api.status(&session_id).expect("v2 status");
    let projection = LegacyRunProjection {
        session_id: session.to_owned(),
        submission_id: receipt.submission_id.to_string(),
        run_id: Some(run_id.clone()),
        reply_digest: run.reply.as_deref().map(dual_read::reply_digest),
        terminal: dual_read::terminal_from_v2(run.outcome, run.stop_reason.as_ref()),
        visibility: snapshot.agent_state.status,
    };
    // 逆序退役 v2 装配。
    builtin
        .unmount(&PluginId::from(AgentRuntimeService::NAME))
        .await
        .expect("retire v2 runtime");
    builtin
        .unmount(&PluginId::from(LlmRuntimeService::NAME))
        .await
        .expect("retire model");
    builtin
        .unmount(&PluginId::from(ContextService::NAME))
        .await
        .expect("retire context");
    builtin
        .unmount(&PluginId::from(SessionService::NAME))
        .await
        .expect("retire session");
    builtin
        .unmount(&PluginId::from(SessionMetaService::NAME))
        .await
        .expect("retire session meta");
    builtin
        .unmount(&PluginId::from(TranscriptService::NAME))
        .await
        .expect("retire transcript");
    backend.dispose().await.expect("retire transcript backend");
    V2Run { projection, run_id }
}

/// 报告落盘到工作区忽略的 target/ 目录（运行证据，不进入版本库）。
fn write_report(name: &str, report: &DualReadReport) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("target")
        .join("pr7-dual-read");
    std::fs::create_dir_all(&dir).expect("create report dir");
    let path = dir.join(name);
    let bytes = serde_json::to_vec_pretty(report).expect("serialize report");
    std::fs::write(&path, bytes).expect("write report");
    path
}

async fn wait_terminal(
    adapter: &core_bootstrap::host_adapter::KernelHostAdapter,
    run_id: &RunId,
) -> RunTerminal {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let snapshot = adapter.snapshot(run_id.clone()).await.expect("snapshot");
        if let RunState::Terminated(terminal) = snapshot.state {
            return terminal;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "kernel run did not terminate"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn dual_read_same_input_is_consistent_and_reports() {
    // 真实会话栈要求 UUID 形状会话标识；两侧使用同一会话身份。
    let session = "11111111-2222-4333-8444-555555555555";
    let input = "hello";
    let reply = "echo: hello";

    // 旧权威侧：真实 v2 Runtime＋脚本模型。
    let v2 = run_v2(session, input, reply).await;
    assert_eq!(
        v2.projection.terminal,
        dual_read::TerminalCategory::Completed
    );
    assert_eq!(v2.projection.visibility, VisibilityStatus::Idle);

    // 新链侧：真实宿主适配＋真实四端口＋脚本 ModelPort。
    let assembly = KernelAssembly::text_only(vec![text_round(reply)]).await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let receipt = adapter
        .prompt(same_request(session, input), Some("message-dual"))
        .await
        .expect("kernel prompt maps");
    let HostPromptDisposition::Started(handle) = &receipt.disposition else {
        panic!("kernel prompt starts");
    };
    let terminal = wait_terminal(&adapter, &handle.run_id).await;
    if terminal != RunTerminal::Completed {
        use agent_runtime_contracts::agent_kernel::{HistoryQuery, RunStore};
        let page = assembly
            .store
            .history(HistoryQuery {
                turn_id: receipt.turn_id.clone(),
                run_id: Some(handle.run_id.clone()),
                after_commit_seq: None,
                limit: 1_000,
            })
            .await
            .expect("history");
        let kinds: Vec<_> = page.facts.iter().map(|fact| fact.fact.kind()).collect();
        panic!(
            "kernel run ended {terminal:?}; facts={kinds:?}; sends={}",
            assembly.sends.load(std::sync::atomic::Ordering::SeqCst)
        );
    }
    assert_eq!(assembly.sends.load(std::sync::atomic::Ordering::SeqCst), 1);

    let snapshot = adapter
        .snapshot(handle.run_id.clone())
        .await
        .expect("snapshot");
    let status = adapter
        .status(&SessionId::new(session))
        .await
        .expect("kernel status");
    let kernel_reply = adapter
        .committed_reply(&receipt.turn_id, &handle.run_id)
        .await
        .expect("reply projection");
    assert_eq!(kernel_reply.as_deref(), Some(reply));

    // 跨链登记：同一逻辑输入的 v2 run 与 kernel run 关联。
    adapter
        .identity()
        .register_link(IdentityLink {
            legacy_kind: "v2_run".to_owned(),
            legacy_id: v2.run_id.clone(),
            turn_id: Some(receipt.turn_id.clone()),
            run_id: Some(handle.run_id.clone()),
            mapping_reason: "dual-read same logical prompt".to_owned(),
        })
        .expect("cross link");

    let kernel_projection = KernelRunProjection {
        turn_id: receipt.turn_id.as_str().to_owned(),
        run_id: handle.run_id.as_str().to_owned(),
        operation_id: receipt.operation_id.as_str().to_owned(),
        binding_digest: digest::run_binding_digest(&snapshot.binding)
            .expect("binding digest")
            .value,
        reply_digest: kernel_reply.as_deref().map(dual_read::reply_digest),
        terminal: dual_read::terminal_from_kernel(terminal),
        visibility: status.status,
    };
    let report = dual_read::compare(DualReadInput {
        legacy: &v2.projection,
        kernel: &kernel_projection,
        identity: adapter.identity(),
        session_id: &SessionId::new(session),
        prompt_key: "message-dual",
        expected_binding_digest: &receipt.binding_digest,
    })
    .expect("comparison runs");
    assert!(
        report.consistent,
        "dual read must be consistent: {report:?}"
    );
    assert!(!report.cutover_blocked);
    assert!(report.checks.iter().all(|check| check.matched));
    let path = write_report("consistent-report.json", &report);
    assert!(path.is_file());
    assembly.retire().await;
}

#[tokio::test]
async fn dual_read_result_divergence_blocks_cutover() {
    let session = "66666666-7777-4888-8999-aaaaaaaaaaaa";
    let input = "hello";

    // 两侧脚本故意分歧：v2 回 echo，kernel 回不同正文。
    let v2 = run_v2(session, input, "echo: hello").await;
    let assembly = KernelAssembly::text_only(vec![text_round("divergent reply")]).await;
    let adapter = assembly.facade(binding_facts(assembly.catalog_digest.clone()));
    let receipt = adapter
        .prompt(same_request(session, input), Some("message-dual"))
        .await
        .expect("kernel prompt maps");
    let HostPromptDisposition::Started(handle) = &receipt.disposition else {
        panic!("kernel prompt starts");
    };
    let terminal = wait_terminal(&adapter, &handle.run_id).await;
    let snapshot = adapter
        .snapshot(handle.run_id.clone())
        .await
        .expect("snapshot");
    let status = adapter
        .status(&SessionId::new(session))
        .await
        .expect("kernel status");
    let kernel_reply = adapter
        .committed_reply(&receipt.turn_id, &handle.run_id)
        .await
        .expect("reply projection");
    adapter
        .identity()
        .register_link(IdentityLink {
            legacy_kind: "v2_run".to_owned(),
            legacy_id: v2.run_id.clone(),
            turn_id: Some(receipt.turn_id.clone()),
            run_id: Some(handle.run_id.clone()),
            mapping_reason: "dual-read same logical prompt".to_owned(),
        })
        .expect("cross link");
    let kernel_projection = KernelRunProjection {
        turn_id: receipt.turn_id.as_str().to_owned(),
        run_id: handle.run_id.as_str().to_owned(),
        operation_id: receipt.operation_id.as_str().to_owned(),
        binding_digest: digest::run_binding_digest(&snapshot.binding)
            .expect("binding digest")
            .value,
        reply_digest: kernel_reply.as_deref().map(dual_read::reply_digest),
        terminal: dual_read::terminal_from_kernel(terminal),
        visibility: status.status,
    };
    let report = dual_read::compare(DualReadInput {
        legacy: &v2.projection,
        kernel: &kernel_projection,
        identity: adapter.identity(),
        session_id: &SessionId::new(session),
        prompt_key: "message-dual",
        expected_binding_digest: &receipt.binding_digest,
    })
    .expect("comparison runs");
    assert!(!report.consistent);
    assert!(
        report.cutover_blocked,
        "result divergence must block cutover"
    );
    assert!(
        report
            .mismatches
            .iter()
            .any(|mismatch| mismatch.category == "result.reply")
    );
    let path = write_report("divergent-report.json", &report);
    assert!(path.is_file());
    assembly.retire().await;
}
