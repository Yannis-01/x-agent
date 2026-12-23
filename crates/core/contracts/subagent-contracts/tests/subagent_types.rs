//! 子代理契约数据类型的构造与序列化形状。
//!
//! 这里钉住三类对外契约：`DispatchResult` 的 `form` 标签、恢复候选的分类取值，
//! 以及调用方上下文携带的派发来源。字段名或序列化形状一旦漂移，上层派发、
//! 恢复与查询链路会在运行期崩坏，所以在这里固定。

use core_contracts::{AgentId, SessionId};
use subagent_contracts::TaskId;
use subagent_contracts::subagent::*;

#[test]
fn dispatch_result_is_tagged_by_form() {
    let sync = DispatchResult::Sync(SyncResult {
        content: None,
        tool_calls: 0,
        duration_ms: 12,
        usage: Default::default(),
        agent_id: AgentId::from("agent-1"),
        actual_form: SubagentForm::Sync,
    });
    let json = serde_json::to_value(&sync).unwrap();
    assert_eq!(json["form"], "Sync");
}

#[test]
fn recovery_candidates_keep_their_classification() {
    let candidate = RecoveryCandidate {
        agent_id: AgentId::from("agent-1"),
        error_type: RecoveryCandidateErrorType::RateLimit,
        status: RecoveryCandidateStatus::RecommendedRetry,
        summary: "no output".into(),
    };
    let json = serde_json::to_value(&candidate).unwrap();
    assert_eq!(json["error_type"], "rate_limit");
    assert_eq!(json["status"], "recommended_retry");
}

#[test]
fn caller_context_carries_the_dispatching_agent() {
    let caller = CallerContext {
        session_id: SessionId::from("session-1"),
        agent_id: AgentId::from("lead"),
        agent_type: None,
    };
    assert_eq!(caller.agent_id.as_str(), "lead");
}

#[test]
fn every_dispatch_form_keeps_its_wire_name() {
    let background = DispatchResult::Background(BackgroundResult {
        agent_id: AgentId::from("agent-1"),
        description: "review".into(),
        task_prompt: "review the diff".into(),
        output_path: Some("output.json".into()),
        result_owner: ResultOwner::Parent,
        task_id: Some(TaskId::from("task-1")),
    });
    let json = serde_json::to_value(&background).unwrap();
    assert_eq!(json["form"], "Background");
    assert_eq!(json["task_id"], "task-1");

    let inherited = DispatchResult::Inherited(InheritedResult {
        agent_id: AgentId::from("agent-1"),
        task_id: Some(TaskId::from("task-2")),
        workspace_path: None,
        workspace_branch: None,
    });
    let json = serde_json::to_value(&inherited).unwrap();
    assert_eq!(json["form"], "Inherited");
    assert_eq!(json["task_id"], "task-2");

    // 静默派发落在同一组变体里：没有任务编号，字段为 `null`，形态不多出一支。
    let silent = DispatchResult::Inherited(InheritedResult {
        agent_id: AgentId::from("agent-1"),
        task_id: None,
        workspace_path: None,
        workspace_branch: None,
    });
    let json = serde_json::to_value(&silent).unwrap();
    assert_eq!(json["form"], "Inherited");
    assert!(json["task_id"].is_null());
}

#[test]
fn recovery_candidate_classifications_serialize_as_snake_case() {
    let cases = [
        (RecoveryCandidateErrorType::RateLimit, "rate_limit"),
        (RecoveryCandidateErrorType::ApiError, "api_error"),
        (
            RecoveryCandidateErrorType::NoResponseRequested,
            "no_response_requested",
        ),
    ];
    for (error_type, expected) in cases {
        assert_eq!(serde_json::to_value(error_type).unwrap(), expected);
    }

    let cases = [
        (
            RecoveryCandidateStatus::RecommendedRetry,
            "recommended_retry",
        ),
        (RecoveryCandidateStatus::ManualRetry, "manual_retry"),
    ];
    for (status, expected) in cases {
        assert_eq!(serde_json::to_value(status).unwrap(), expected);
    }
}

#[test]
fn run_mode_and_isolation_mode_serialize_as_snake_case() {
    assert_eq!(serde_json::to_value(RunMode::Sync).unwrap(), "sync");
    assert_eq!(
        serde_json::to_value(RunMode::Background).unwrap(),
        "background"
    );
    assert_eq!(
        serde_json::to_value(IsolationMode::Worktree).unwrap(),
        "worktree"
    );
    assert_eq!(serde_json::to_value(ResultOwner::Parent).unwrap(), "parent");
    assert_eq!(serde_json::to_value(ResultOwner::Caller).unwrap(), "caller");
}

#[test]
fn subagent_status_and_form_serialize_as_snake_case() {
    let cases = [
        (SubagentStatus::Pending, "pending"),
        (SubagentStatus::Running, "running"),
        (SubagentStatus::Completed, "completed"),
        (SubagentStatus::Failed, "failed"),
        (SubagentStatus::Terminated, "terminated"),
    ];
    for (status, expected) in cases {
        assert_eq!(serde_json::to_value(status).unwrap(), expected);
    }

    let cases = [
        (SubagentForm::Sync, "sync"),
        (SubagentForm::Background, "background"),
        (SubagentForm::InheritFork, "inherit_fork"),
    ];
    for (form, expected) in cases {
        assert_eq!(serde_json::to_value(form).unwrap(), expected);
    }
}

#[test]
fn dispatch_input_call_context_and_sync_result_have_defaults_for_port_stubs() {
    let input = DispatchInput::default();
    assert!(input.description.is_empty());
    assert!(input.task_prompt.is_empty());
    assert!(input.run_mode.is_none());

    let caller = CallerContext::default();
    assert_eq!(caller.agent_id, AgentId::default());

    let sync = SyncResult {
        content: Some("done".into()),
        ..Default::default()
    };
    assert_eq!(sync.actual_form, SubagentForm::Sync);
    assert_eq!(sync.agent_id, AgentId::default());
}

#[test]
fn run_mode_carries_the_three_ways_to_run_and_fork_is_one_of_them() {
    // 运行方式只有三档：静默是独立开关，不再是运行方式。
    for (mode, expected) in [
        (RunMode::Sync, "sync"),
        (RunMode::Background, "background"),
        (RunMode::Fork, "fork"),
    ] {
        assert_eq!(serde_json::to_value(mode).unwrap(), expected);
    }

    let input = DispatchInput {
        description: "review".into(),
        task_prompt: "review the diff".into(),
        run_mode: Some(RunMode::Fork),
        ..DispatchInput::default()
    };
    let json = serde_json::to_value(&input).unwrap();
    assert_eq!(json["run_mode"], "fork");
    // 形态只有这一个入口：旧的布尔字段已经不存在。
    assert!(json.get("inherit_context").is_none());
    assert!(json.get("ephemeral").is_none());

    let restored: DispatchInput = serde_json::from_value(json).unwrap();
    assert_eq!(restored.run_mode, Some(RunMode::Fork));
}

#[test]
fn a_silent_request_and_its_extra_values_round_trip() {
    let mut extra = agent_runtime_contracts::execution_and_scheduling::AgentExtras::new();
    extra.insert("caller".into(), serde_json::json!({ "workflow": "review" }));

    let input = DispatchInput {
        description: "review".into(),
        task_prompt: "review the diff".into(),
        silent: Some(true),
        extra: Some(extra.clone()),
        ..DispatchInput::default()
    };
    let json = serde_json::to_value(&input).unwrap();
    assert_eq!(json["silent"], true);
    assert_eq!(json["extra"]["caller"]["workflow"], "review");

    let restored: DispatchInput = serde_json::from_value(json).unwrap();
    assert_eq!(restored.silent, Some(true));
    assert_eq!(restored.extra, Some(extra));

    // 两者都是可选参数：旧载荷没有这两个键时读回 `None`（按默认非静默、无扩展处理），
    // 而不是解析失败。
    let legacy = serde_json::json!({
        "description": "review",
        "task_prompt": "review the diff",
    });
    let restored: DispatchInput = serde_json::from_value(legacy).unwrap();
    assert_eq!(restored.silent, None);
    assert_eq!(restored.extra, None);
    assert!(!restored.silent.unwrap_or_default());
}

#[test]
fn a_subagent_task_round_trips_with_its_lifecycle_fields() {
    let task = SubagentTask {
        submission_id: Some("submission-1".into()),
        agent_id: AgentId::from("agent-1"),
        parent_agent_id: Some(AgentId::from("lead")),
        parent_session_id: SessionId::from("session-1"),
        agent_type: None,
        description: "review".into(),
        form: SubagentForm::Background,
        status: SubagentStatus::Running,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        terminal_at: None,
    };

    let json = serde_json::to_value(&task).unwrap();
    assert_eq!(json["submission_id"], "submission-1");
    assert_eq!(json["form"], "background");
    assert_eq!(json["status"], "running");
    assert!(json["terminal_at"].is_null());

    let restored: SubagentTask = serde_json::from_value(json).unwrap();
    assert_eq!(restored, task);
}

#[test]
fn a_background_subagent_result_keeps_its_task_id() {
    let result = SubagentResult {
        agent_id: AgentId::from("agent-1"),
        task_id: Some(TaskId::from("task-1")),
        status: SubagentStatus::Running,
        summary: None,
        output_path: Some("output.json".into()),
        terminal_at: None,
        usage: None,
        error_type: None,
    };

    let json = serde_json::to_value(&result).unwrap();
    assert_eq!(json["task_id"], "task-1");
    let restored: SubagentResult = serde_json::from_value(json).unwrap();
    assert_eq!(restored, result);

    let sync = SubagentResult {
        task_id: None,
        ..result
    };
    assert!(serde_json::to_value(&sync).unwrap()["task_id"].is_null());
}

#[test]
fn a_recovery_pipeline_result_round_trips() {
    let result = RecoveryPipelineResult {
        attempts: vec![RecoveryAttempt {
            agent_id: AgentId::from("agent-1"),
            success: true,
            error: None,
        }],
        rejected_agent_ids: vec![AgentId::from("agent-2")],
    };

    let json = serde_json::to_value(&result).unwrap();
    assert_eq!(json["rejected_agent_ids"][0], "agent-2");
    let restored: RecoveryPipelineResult = serde_json::from_value(json).unwrap();
    assert_eq!(restored, result);
}

#[test]
fn terminate_and_resume_results_expose_their_outcome() {
    let terminated = TerminateResult {
        agent_id: AgentId::from("agent-1"),
        status: SubagentStatus::Terminated,
        aborted: true,
        disposed: false,
    };
    assert!(terminated.aborted);

    let resumed = ResumeResult {
        agent_id: AgentId::from("agent-1"),
        submission_id: "submission-2".into(),
        status: SubagentStatus::Running,
    };
    assert_eq!(resumed.submission_id, "submission-2");
}

#[test]
fn subagent_metadata_uses_camel_case_keys_and_omits_absent_facts() {
    let started = chrono::DateTime::parse_from_rfc3339("2026-12-10T12:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let metadata = SubagentMetadata {
        agent_type: Some("reviewer".into()),
        worktree_path: Some("/worktrees/agent-1".into()),
        nested_agent_depth: Some(2),
        description: Some("review the diff".into()),
        parent_session_id: Some(SessionId::from("session-1")),
        status: Some(SubagentStatus::Completed),
        start_time: Some(started),
        end_time: Some(started),
    };

    let json = serde_json::to_value(&metadata).unwrap();
    // 字段名是文件格式契约：改成 snake_case 会让既有 `agent-<id>.meta.json` 读不出来。
    assert_eq!(json["agentType"], "reviewer");
    assert_eq!(json["worktreePath"], "/worktrees/agent-1");
    assert_eq!(json["nestedAgentDepth"], 2);
    assert_eq!(json["description"], "review the diff");
    // `parentID` 的 `ID` 是既有对外字段名，不用 `parentSessionId`。
    assert_eq!(json["parentID"], "session-1");
    assert_eq!(json["status"], "completed");
    assert_eq!(json["startTime"], "2026-12-10T12:00:00Z");
    assert_eq!(json["endTime"], "2026-12-10T12:00:00Z");
    assert_eq!(json.as_object().unwrap().len(), 8);

    // 没有的事实整个键都不出现：读方据此区分“未知”与“已知为空”。
    let empty = serde_json::to_value(SubagentMetadata::default()).unwrap();
    assert_eq!(empty, serde_json::json!({}));

    let restored: SubagentMetadata = serde_json::from_value(json).unwrap();
    assert_eq!(restored, metadata);
}

#[test]
fn a_metadata_location_carries_the_parent_session_and_the_agent() {
    let location = SubagentMetadataLocation {
        parent_session_id: SessionId::from("session-1"),
        agent_id: AgentId::from("agent-1"),
    };

    let json = serde_json::to_value(&location).unwrap();
    assert_eq!(json["parent_session_id"], "session-1");
    assert_eq!(json["agent_id"], "agent-1");
    let restored: SubagentMetadataLocation = serde_json::from_value(json).unwrap();
    assert_eq!(restored, location);
}
