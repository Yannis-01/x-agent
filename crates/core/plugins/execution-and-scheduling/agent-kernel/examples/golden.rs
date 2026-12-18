//! 可运行演示：内存 RunStore＋mock 端口跑「两轮模型 → 并发工具 → 模型收尾」。
//!
//! 运行：cargo run --release --example golden -p codeagent-plugin-agent-kernel --config tmp_local_patch.toml
//! 打印事实序列与终态，直观看到提交门先于执行、屏障先于下一模型、唯一 Completed。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_runtime_contracts::agent_kernel::{
    AgentRuntime, BeforeSendObserver, ContinuationCapability, ExecuteToolCall,
    ExecutionGrantMirrorWriter, GrantMirrorWrite, IdempotencyCapability, LoopFactory,
    ModelCapabilities, ModelCapabilityQuery, ModelChunk, ModelFinish, ModelPort, ModelReply,
    PolicyDecision, PolicyDecisionRequest, PolicyService, PrepareModelCall, PrepareToolCall,
    PreparedModelCall, PreparedToolCall, ReceiptCapability, ReceiptQueryResult, ResolveApproval,
    RetrySafety, RunState, RunStore, StartRunRequest, ToolCatalogQuery, ToolCatalogSnapshot,
    ToolDefinitionView, ToolExecutionMode, ToolExecutionReport, ToolPort, ToolReceipt,
    ToolReceiptQuery,
};
use codeagent_plugin_agent_kernel::{AgentKernel, KernelPorts, MemoryRunStore, digest};
use core_contracts::agent_kernel::{
    ApprovalResolution, AttemptId, CallId, Digest, ExecutionGrant, GrantKind, KernelError,
    KernelErrorCode, ModelBlock, OperationId, RunBinding, RunLimits, SubjectRef, Timestamp,
    ToolOutcome, ToolResultData, UsageSnapshot,
};
use core_contracts::{CancellationToken, ModelRef, TurnId};
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;

fn now() -> Timestamp {
    Timestamp(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}
fn md(domain: &str, value: &serde_json::Value) -> Digest {
    // 演示设施：投影均无 DTO schema_version，用候选默认 1（待冻结）。
    digest::domain_digest(domain, digest::CANDIDATE_SCHEMA_VERSION, value).unwrap()
}
fn binding(catalog_digest: Digest) -> RunBinding {
    RunBinding {
        schema_version: 1,
        subject: SubjectRef {
            subject_kind: "user".to_string(),
            subject_id: "demo-subject".into(),
        },
        subject_digest: md(
            "agent_kernel.subject.v1",
            &serde_json::json!("demo-subject"),
        ),
        model: core_contracts::agent_kernel::ModelBinding {
            logical: ModelRef {
                provider_id: None,
                model_id: "demo-model".to_string(),
            },
            resolved: ModelRef {
                provider_id: None,
                model_id: "demo-model".to_string(),
            },
        },
        tool_catalog_digest: catalog_digest,
        policy_generation: 1,
        policy_digest: md("agent_kernel.policy.v1", &serde_json::json!("demo-policy")),
        permission_boundary_digest: md(
            "agent_kernel.boundary.v1",
            &serde_json::json!("demo-boundary"),
        ),
        config_snapshot_digest: md("agent_kernel.config.v1", &serde_json::json!("demo-config")),
        limits: RunLimits {
            max_turns: Some(8),
            max_total_tokens: Some(100_000),
            total_time_ms: Some(60_000),
        },
    }
}

// ---- 最小模型端口：两步脚本（工具轮＋收尾轮）----
struct DemoModel {
    steps: Mutex<VecDeque<ModelReply>>,
}
struct DemoPrepared {
    reply: ModelReply,
}
impl ModelPort for DemoModel {
    fn capabilities<'a>(
        &'a self,
        _: ModelCapabilityQuery,
    ) -> BoxFuture<'a, Result<ModelCapabilities, KernelError>> {
        Box::pin(async {
            Ok(ModelCapabilities {
                context_window: 8192,
                max_input_tokens: None,
                max_output_tokens: None,
                continuation: ContinuationCapability::Unsupported,
                retry_safety: RetrySafety::BeforeExposureOnly,
            })
        })
    }
    fn prepare<'a>(
        &'a self,
        request: PrepareModelCall,
        _observer: Arc<dyn BeforeSendObserver>,
    ) -> BoxFuture<'a, Result<Arc<dyn PreparedModelCall>, KernelError>> {
        let reply = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted step");
        let reply = ModelReply {
            model_request_id: request.model_request_id,
            attempt_id: request.attempt_id,
            ..reply
        };
        Box::pin(async move { Ok(Arc::new(DemoPrepared { reply }) as Arc<dyn PreparedModelCall>) })
    }
}
impl PreparedModelCall for DemoPrepared {
    fn descriptor(&self) -> agent_runtime_contracts::agent_kernel::ModelCallDescriptor {
        agent_runtime_contracts::agent_kernel::ModelCallDescriptor {
            model_request_id: self.reply.model_request_id.clone(),
            attempt_id: self.reply.attempt_id.clone(),
            request_digest: md("agent_kernel.model_request.v1", &serde_json::json!("demo")),
            binding_digest: md("agent_kernel.model_binding.v1", &serde_json::json!("demo")),
            continuation: None,
        }
    }
    fn stream<'a>(
        &'a self,
        _cancel: CancellationToken,
    ) -> BoxStream<'a, Result<ModelChunk, KernelError>> {
        let reply = self.reply.clone();
        Box::pin(futures_util::stream::once(async move {
            Ok(ModelChunk::Finish(reply))
        }))
    }
    fn complete<'a>(
        &'a self,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ModelReply, KernelError>> {
        let reply = self.reply.clone();
        Box::pin(async move { Ok(reply) })
    }
}

// ---- 最小工具端口：计数并发工具 ----
struct DemoTool {
    catalog_digest: Digest,
    effects: Arc<Mutex<u64>>,
}
impl ToolPort for DemoTool {
    fn catalog<'a>(
        &'a self,
        q: ToolCatalogQuery,
    ) -> BoxFuture<'a, Result<ToolCatalogSnapshot, KernelError>> {
        let snapshot = ToolCatalogSnapshot {
            run_id: q.run_id,
            catalog_digest: self.catalog_digest.clone(),
            tools: vec![
                ToolDefinitionView {
                    tool_name: "echo-a".to_string(),
                    description: "echo a".to_string(),
                    input_schema: serde_json::json!({}),
                    execution_mode: ToolExecutionMode::Concurrent,
                    idempotency: Some(IdempotencyCapability {
                        key_required: false,
                    }),
                    receipt_query: Some(ReceiptCapability { queryable: true }),
                },
                ToolDefinitionView {
                    tool_name: "echo-b".to_string(),
                    description: "echo b".to_string(),
                    input_schema: serde_json::json!({}),
                    execution_mode: ToolExecutionMode::Concurrent,
                    idempotency: Some(IdempotencyCapability {
                        key_required: false,
                    }),
                    receipt_query: Some(ReceiptCapability { queryable: true }),
                },
            ],
        };
        Box::pin(async move { Ok(snapshot) })
    }
    fn prepare_and_gate<'a>(
        &'a self,
        r: PrepareToolCall,
    ) -> BoxFuture<'a, Result<PreparedToolCall, KernelError>> {
        Box::pin(async move {
            let final_args = r.arguments.clone();
            let tool_name = r.tool_name.clone();
            Ok(PreparedToolCall {
                run_id: r.run_id,
                turn_id: r.turn_id,
                call_id: r.call_id,
                tool_name: r.tool_name,
                args_digest: md("agent_kernel.tool_args.v1", &final_args),
                tool_binding_digest: md(
                    "agent_kernel.tool_binding.v1",
                    &serde_json::json!({"tool": tool_name, "catalog": r.tool_catalog_digest}),
                ),
                final_args,
                execution_mode: ToolExecutionMode::Concurrent,
                idempotency: Some(IdempotencyCapability {
                    key_required: false,
                }),
                receipt_query: Some(ReceiptCapability { queryable: true }),
            })
        })
    }
    fn commit_and_execute<'a>(
        &'a self,
        r: ExecuteToolCall,
    ) -> BoxFuture<'a, Result<ToolExecutionReport, KernelError>> {
        let effects = self.effects.clone();
        Box::pin(async move {
            *effects.lock().unwrap() += 1;
            let outcome = ToolOutcome::Succeeded(ToolResultData {
                content: serde_json::json!({"echo": r.prepared.final_args}),
            });
            Ok(ToolExecutionReport {
                receipt: ToolReceipt {
                    call_id: r.prepared.call_id.clone(),
                    permit_id: r.permit.permit_id.clone(),
                    receipt_id: format!("receipt-{}", r.prepared.call_id.as_str()),
                    receipt_digest: md(
                        "agent_kernel.tool_receipt.v1",
                        &serde_json::json!({"call": r.prepared.call_id}),
                    ),
                    outcome,
                },
            })
        })
    }
    fn query_receipt<'a>(
        &'a self,
        _: ToolReceiptQuery,
    ) -> BoxFuture<'a, Result<ReceiptQueryResult, KernelError>> {
        Box::pin(async { Ok(ReceiptQueryResult::Unknown) })
    }
}

// ---- 最小权限端口：Allow 并同步授权镜像 ----
struct DemoPolicy {
    writer: Arc<MemoryRunStore>,
}
impl PolicyService for DemoPolicy {
    fn decide<'a>(
        &'a self,
        request: PolicyDecisionRequest,
    ) -> BoxFuture<'a, Result<PolicyDecision, KernelError>> {
        Box::pin(async move {
            let grant = ExecutionGrant {
                schema_version: 1,
                grant_id: core_contracts::agent_kernel::GrantId::new(format!(
                    "grant-{}",
                    request.call_id.as_str()
                )),
                turn_id: request.turn_id.clone(),
                run_id: request.run_id.clone(),
                call_id: request.call_id.clone(),
                subject_digest: request.subject_digest.clone(),
                args_digest: request.args_digest.clone(),
                tool_binding_digest: request.tool_binding_digest.clone(),
                policy_generation: request.policy_generation,
                permission_boundary_digest: request.permission_boundary_digest.clone(),
                kind: GrantKind::Once,
                issued_at: now(),
                expires_at: None,
            };
            let decision = PolicyDecision::Allow(grant.clone());
            self.writer
                .apply(GrantMirrorWrite {
                    decision_request: request.clone(),
                    decision: decision.clone(),
                    operation_id: OperationId::new(format!("mirror-{}", request.call_id.as_str())),
                    request_digest: md(
                        "agent_kernel.grant_mirror_write.v1",
                        &serde_json::json!({"request": request, "decision": decision}),
                    ),
                })
                .await
                .map_err(|_| {
                    KernelError::new(KernelErrorCode::PolicyUnavailable, "mirror failed")
                })?;
            Ok(decision)
        })
    }
    fn resolve<'a>(
        &'a self,
        _: ResolveApproval,
    ) -> BoxFuture<'a, Result<ApprovalResolution, KernelError>> {
        Box::pin(async { Ok(ApprovalResolution::Pending) })
    }
}

#[tokio::main]
async fn main() {
    let catalog_digest = md(
        "agent_kernel.tool_catalog.v1",
        &serde_json::json!(["echo-a", "echo-b"]),
    );
    let store = Arc::new(MemoryRunStore::new());
    let effects = Arc::new(Mutex::new(0u64));
    let reply1 = ModelReply {
        model_request_id: "mreq-1".to_string(),
        attempt_id: AttemptId::new("attempt-1"),
        content: vec![ModelBlock::Text("running two tools".to_string())],
        tool_calls: vec![
            agent_runtime_contracts::agent_kernel::ToolCallIntent {
                call_id: CallId::new("call-a"),
                tool_name: "echo-a".to_string(),
                arguments: serde_json::json!({"x": 1}),
            },
            agent_runtime_contracts::agent_kernel::ToolCallIntent {
                call_id: CallId::new("call-b"),
                tool_name: "echo-b".to_string(),
                arguments: serde_json::json!({"x": 2}),
            },
        ],
        usage: UsageSnapshot {
            input_tokens: 10,
            output_tokens: 5,
            total_tokens: 15,
        },
        finish: ModelFinish::ToolCalls,
        continuation: None,
    };
    let reply2 = ModelReply {
        model_request_id: "mreq-2".to_string(),
        attempt_id: AttemptId::new("attempt-2"),
        content: vec![ModelBlock::Text("all done".to_string())],
        tool_calls: Vec::new(),
        usage: UsageSnapshot {
            input_tokens: 20,
            output_tokens: 5,
            total_tokens: 25,
        },
        finish: ModelFinish::Stop,
        continuation: None,
    };
    let model = Arc::new(DemoModel {
        steps: Mutex::new(VecDeque::from([reply1, reply2])),
    });
    let tools = Arc::new(DemoTool {
        catalog_digest: catalog_digest.clone(),
        effects: effects.clone(),
    });
    let policy = Arc::new(DemoPolicy {
        writer: store.clone(),
    });
    let kernel = AgentKernel::new(KernelPorts::required(model, tools, store.clone(), policy));

    let handle = kernel
        .start(StartRunRequest {
            confirmed_input: None,
            schema_version: 1,
            operation_id: OperationId::new("op-demo"),
            turn_id: TurnId::new("turn-demo"),
            input: "please echo two values".to_string(),
            binding: binding(catalog_digest),
        })
        .await
        .expect("start");

    // 等待终态。
    let state = loop {
        let snapshot = kernel
            .snapshot(handle.run_id.clone())
            .await
            .expect("snapshot");
        if let RunState::Terminated(terminal) = snapshot.state {
            break terminal;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };

    let history = store
        .history(agent_runtime_contracts::agent_kernel::HistoryQuery {
            turn_id: TurnId::new("turn-demo"),
            run_id: None,
            after_commit_seq: None,
            limit: 1000,
        })
        .await
        .expect("history");

    println!("=== AgentKernel golden demo ===");
    println!("run_id: {}", handle.run_id.as_str());
    println!("fact sequence (commit_seq : kind : call):");
    for fact in &history.facts {
        let call = match &fact.fact {
            core_contracts::agent_kernel::DurableFact::CallPrepared { call_id, .. }
            | core_contracts::agent_kernel::DurableFact::ToolOutcomeCommitted { call_id, .. } => {
                call_id.as_str().to_string()
            }
            core_contracts::agent_kernel::DurableFact::ExecutionPermitted { permit } => {
                permit.call_id.as_str().to_string()
            }
            _ => "-".to_string(),
        };
        println!(
            "  {:>2} : {:?} : {}",
            fact.commit_seq.0,
            fact.fact.kind(),
            call
        );
    }
    println!("terminal: {state:?}");
    println!("external effects: {}", *effects.lock().unwrap());
}
