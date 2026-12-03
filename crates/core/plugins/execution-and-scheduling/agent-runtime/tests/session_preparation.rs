//! 用预设调用序列核对会话查询、创建冲突恢复和配置冲突的处理顺序。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::*;
use codeagent_plugin_agent_runtime::{AgentRuntimeService, DefaultLoopFactory};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

mod support;

enum Call {
    Query(Option<SessionData>),
    Create(Result<SessionData, SessionDelegateError>),
    Resume(Result<SessionData, SessionDelegateError>),
}

#[derive(Clone)]
struct Sessions(Arc<Mutex<VecDeque<Call>>>);

impl Sessions {
    fn new(calls: impl IntoIterator<Item = Call>) -> Self {
        Self(Arc::new(Mutex::new(calls.into_iter().collect())))
    }

    fn next(&self) -> Call {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected session call")
    }

    fn assert_finished(&self) {
        assert!(self.0.lock().unwrap().is_empty());
    }
}

impl SessionDelegate for Sessions {
    async fn query_session(
        &self,
        input: SessionQueryInput,
    ) -> Result<Option<SessionData>, SessionDelegateError> {
        assert_eq!(input.session_id.as_str(), "session");
        match self.next() {
            Call::Query(result) => Ok(result),
            _ => panic!("unexpected query"),
        }
    }

    async fn create_session(
        &self,
        input: SessionCreateInput,
    ) -> Result<SessionData, SessionDelegateError> {
        assert_eq!(input.session_id.as_str(), "session");
        match self.next() {
            Call::Create(result) => result,
            _ => panic!("unexpected create"),
        }
    }

    async fn resume_session(
        &self,
        input: SessionResumeInput,
    ) -> Result<SessionData, SessionDelegateError> {
        assert_eq!(input.session_id.as_str(), "session");
        match self.next() {
            Call::Resume(result) => result,
            _ => panic!("unexpected resume"),
        }
    }
}

fn request() -> RunAgentRequest {
    RunAgentRequest::new(
        "session".into(),
        Prompt::text("hello"),
        AgentOptions::new("agent".into(), "assistant"),
    )
}

fn available() -> SessionData {
    SessionData {
        session_id: "session".into(),
        exists: true,
        in_memory: true,
    }
}

fn runtime(
    test_context: &support::TestContext,
    sessions: Sessions,
) -> AgentRuntimeService<DefaultLoopFactory, Sessions> {
    AgentRuntimeService::with_delegates(
        test_context.ctx.clone(),
        RuntimeConfig::default(),
        DefaultLoopFactory::default(),
        sessions,
    )
    .unwrap()
}

/// 首次查询后会话被其他调用者创建，只应再恢复一次。
#[tokio::test]
async fn create_race_resumes_the_existing_session_once() {
    let sessions = Sessions::new([
        Call::Query(None),
        Call::Create(Err(SessionDelegateError::AlreadyExists)),
        Call::Resume(Ok(available())),
    ]);
    let test_context = support::test_context().await;
    let runtime = runtime(&test_context, sessions.clone());
    runtime.run_agent(request()).await.unwrap();
    sessions.assert_finished();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 已发布实例遇到会话消失应拒绝提交，并保留现有代次。
#[tokio::test]
async fn missing_session_rejects_followup_and_preserves_instance() {
    let sessions = Sessions::new([
        Call::Query(Some(available())),
        Call::Query(None),
        Call::Query(Some(available())),
    ]);
    let test_context = support::test_context().await;
    let runtime = runtime(&test_context, sessions.clone());
    let initial = runtime.run_agent(request()).await.unwrap();
    assert_eq!(
        runtime.run_agent(request()).await.unwrap_err(),
        AgentError::SessionNotFound
    );
    let retried = runtime.run_agent(request()).await.unwrap();
    assert_eq!(retried.instance_id, initial.instance_id);
    sessions.assert_finished();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}

/// 配置冲突应在访问会话服务之前返回。
#[tokio::test]
async fn conflicting_options_fail_before_a_session_query() {
    let sessions = Sessions::new([Call::Query(Some(available()))]);
    let test_context = support::test_context().await;
    let runtime = runtime(&test_context, sessions.clone());
    runtime.run_agent(request()).await.unwrap();
    let mut changed = request();
    changed.agent_options.system_prompt = "different instructions".into();
    assert_eq!(
        runtime.run_agent(changed).await.unwrap_err(),
        AgentError::AgentOptionsConflict
    );
    sessions.assert_finished();
    runtime.shutdown(ShutdownMode::Graceful).await.unwrap();
}
