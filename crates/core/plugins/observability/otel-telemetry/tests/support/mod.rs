//! Emit the domain contracts directly, without loading any business plugins.
use agent_runtime_contracts::{
    execution_and_scheduling::{
        AgentIdentity, AgentKind, AgentState, AgentStatus, LoopOutcome, LoopStatus, ToolResult,
        UsageSummary, VisibilityStatus,
    },
    services::execution_and_scheduling::{LoopStage, LoopStageNotification, events as ev},
};
use cordis_plugin_sdk::{Context, Event};
use permission_contracts::events::{
    PermissionReply, PermissionRequestAsked, PermissionRequestAskedProperties,
    PermissionRequestOutcome, PermissionRequestResolved, PermissionRequestResolvedProperties,
};

pub const PRIVATE: &str = "sensitive-content-must-not-leave-the-host";

pub struct Run<'a> {
    ctx: &'a Context,
    session: &'a str,
    id: &'a str,
}

fn state(status: AgentStatus) -> AgentState {
    AgentState {
        status: VisibilityStatus::Idle,
        agent_status: status,
        loop_status: LoopStatus::Idle,
    }
}

fn block() -> ev::BlockLocation {
    ev::BlockLocation {
        message_id: "message-1".into(),
        part_id: "part-1".into(),
        started_at_ms: 1,
    }
}

impl<'a> Run<'a> {
    pub fn untagged(ctx: &'a Context, session: &'a str, id: &'a str) -> Self {
        let run = Self { ctx, session, id };
        run.emit::<ev::LoopStageEvent, _>(LoopStageNotification {
            session_id: session.into(),
            run_id: id.into(),
            turn_id: None,
            stage: LoopStage::LoopStart,
        });
        run
    }

    pub fn start(ctx: &'a Context, session: &'a str, id: &'a str, parent: Option<&str>) -> Self {
        let run = Self { ctx, session, id };
        let mut tags =
            std::collections::BTreeMap::from([("agent_id".into(), format!("agent-{session}"))]);
        if let Some(parent) = parent {
            tags.insert("parent_agent_id".into(), format!("agent-{parent}"));
            run.emit::<ev::AgentCreatedEvent, _>(ev::AgentLifecycle {
                identity: run.identity(),
                agent_state: state(AgentStatus::Creating),
                run_id: None,
                agent_kind: Some(AgentKind::Background),
            });
        }
        let start = LoopStageNotification {
            session_id: session.into(),
            run_id: id.into(),
            turn_id: None,
            stage: LoopStage::LoopStart,
        };
        ctx.emit::<ev::LoopStageEvent>(
            run.envelope(ev::LoopStageEvent::NAME, start)
                .with_tags(tags),
        )
        .unwrap();
        run
    }

    fn identity(&self) -> AgentIdentity {
        AgentIdentity {
            runtime_id: "runtime".into(),
            session_id: self.session.into(),
            agent_instance_id: format!("instance-{}", self.session).into(),
        }
    }

    fn envelope<P>(&self, name: &str, payload: P) -> ev::EventEnvelope<P> {
        ev::EventEnvelope::new(
            format!("{}-{name}", self.id),
            name,
            "2026-12-12T02:00:00.000Z",
            payload,
        )
        .with_session_id(self.session)
    }

    fn emit<E, P>(&self, payload: P)
    where
        E: Event<Args = ev::EventEnvelope<P>>,
    {
        self.ctx.emit::<E>(self.envelope(E::NAME, payload)).unwrap();
    }

    pub fn start_reply(&self) {
        self.emit::<ev::LlmReplyStartedEvent, _>(ev::LlmReplyStarted {
            session_id: self.session.into(),
            run_id: self.id.into(),
            turn_id: "turn/1".into(),
            message_id: "message-1".into(),
            provider_id: "provider".into(),
            model_id: "chat-model".into(),
            mode: PRIVATE.into(),
        });
    }

    pub fn finish_reply(&self, outcome: ev::LlmReplyOutcome) {
        self.emit::<ev::LlmReplyCompletedEvent, _>(ev::LlmReplyCompleted {
            session_id: self.session.into(),
            run_id: self.id.into(),
            turn_id: "turn/1".into(),
            message_id: "message-1".into(),
            provider_id: "provider".into(),
            model_id: "chat-model".into(),
            mode: PRIVATE.into(),
            created_at_ms: 1,
            outcome,
        });
    }

    pub fn rejected_tool(&self) {
        self.emit::<ev::ToolCallStartedEvent, _>(ev::ToolCallStarted {
            session_id: self.session.into(),
            run_id: self.id.into(),
            turn_id: "turn/1".into(),
            call_id: "call-1".into(),
            tool: "shell".into(),
            input: PRIVATE.into(),
            block: block(),
        });
        self.emit::<PermissionRequestAsked, _>(PermissionRequestAskedProperties {
            request_id: "request-1".into(),
            tool: "shell".into(),
            input: [("command".into(), PRIVATE.into())].into_iter().collect(),
            patterns: vec![PRIVATE.into()],
            always: vec![PRIVATE.into()],
            call_id: Some("call-1".into()),
            message_id: None,
            inheritance_tree: None,
        });
        self.emit::<PermissionRequestResolved, _>(PermissionRequestResolvedProperties {
            request_id: "request-1".into(),
            outcome: PermissionRequestOutcome::Rejected,
            reply: Some(PermissionReply::Reject),
            revision: 1,
        });
        self.emit::<ev::ToolCallCompletedEvent, _>(ev::ToolCallCompleted {
            session_id: self.session.into(),
            run_id: self.id.into(),
            turn_id: "turn/1".into(),
            call_id: "call-1".into(),
            tool: "shell".into(),
            input: PRIVATE.into(),
            block: block(),
            result: ToolResult::Rejected {
                reason: PRIVATE.into(),
                code: Some(PRIVATE.into()),
            },
            ended_at_ms: 2,
        });
    }

    pub fn end(self, outcome: LoopOutcome) {
        self.emit::<ev::AgentCompletedEvent, _>(ev::AgentCompleted {
            identity: self.identity(),
            run_id: self.id.into(),
            outcome,
            stop_reason: None,
            abort_requested: false,
            errors: Vec::new(),
            instance_error: None,
            agent_state: state(AgentStatus::Idle),
            usage: UsageSummary {
                prompt_tokens: 13,
                completion_tokens: 7,
                model_requests: 1,
                tool_calls: 0,
            },
            input_origin: Default::default(),
        });
    }
}
