//! `context: fork`：正文怎样交给子代理，以及没有会话、派发失败时怎么办。
//!
//! 这里用替身代替真正的派发模块；替身只记录收到的任务，并给出预设的结果。

use skill_command_contracts::subtask::{
    Execution, ForkCall, Handover, Subtask, SubtaskError, SubtaskRunner, execute,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

/// 派发模块的替身：记下收到的任务，返回预设的结果。
struct FakeRunner {
    result: Mutex<Result<Handover, SubtaskError>>,
    calls: Mutex<Vec<(String, Subtask)>>,
}

impl FakeRunner {
    fn with(result: Result<Handover, SubtaskError>) -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(result),
            calls: Mutex::new(Vec::new()),
        })
    }
}

impl SubtaskRunner for FakeRunner {
    fn run<'a>(
        &'a self,
        session_id: &'a str,
        task: Subtask,
    ) -> Pin<Box<dyn Future<Output = Result<Handover, SubtaskError>> + Send + 'a>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((session_id.to_owned(), task));
            self.result.lock().unwrap().clone()
        })
    }
}

async fn decided(
    runner: Option<&dyn SubtaskRunner>,
    session: Option<&str>,
    fork: bool,
) -> Execution {
    execute(
        runner,
        session,
        ForkCall {
            fork,
            kind: "技能",
            name: "release",
            description: "Ship a release.",
            agent_type: Some("code-reviewer"),
            model: Some("model-x"),
        },
        "Ship it.".to_owned(),
    )
    .await
}

#[tokio::test]
async fn a_body_that_runs_in_the_conversation_is_submitted_unchanged() {
    let runner = FakeRunner::with(Ok(Handover::Started {
        agent_id: String::new(),
    }));
    let execution = decided(Some(runner.as_ref()), Some("session-1"), false).await;
    assert_eq!(execution, Execution::Inline("Ship it.".to_owned()));
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn without_a_session_the_body_runs_in_the_conversation_with_a_notice() {
    let runner = FakeRunner::with(Ok(Handover::Started {
        agent_id: String::new(),
    }));
    let execution = decided(Some(runner.as_ref()), None, true).await;
    let Execution::Inline(content) = execution else {
        panic!("the body should run in the conversation: {execution:?}");
    };
    assert!(
        content.starts_with("（说明：这个技能设置为由子代理执行"),
        "{content}"
    );
    assert!(content.ends_with("Ship it."), "{content}");
    assert!(runner.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_forked_body_is_handed_to_the_subagent_runner() {
    let runner = FakeRunner::with(Ok(Handover::Started {
        agent_id: "agent-1".to_owned(),
    }));
    let execution = decided(Some(runner.as_ref()), Some("session-1"), true).await;
    assert_eq!(
        execution,
        Execution::HandedOver(
            "“release”已交给子代理在后台执行，完成后结果会回到这个会话。".to_owned()
        )
    );
    let calls = runner.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "session-1");
    assert_eq!(
        calls[0].1,
        Subtask {
            name: "release".to_owned(),
            description: "Ship a release.".to_owned(),
            prompt: "Ship it.".to_owned(),
            agent_type: Some("code-reviewer".to_owned()),
            model: Some("model-x".to_owned()),
        }
    );
}

#[tokio::test]
async fn a_subagent_that_ran_synchronously_is_reported_as_finished() {
    let runner = FakeRunner::with(Ok(Handover::Finished));
    let execution = decided(Some(runner.as_ref()), Some("session-1"), true).await;
    assert_eq!(
        execution,
        Execution::HandedOver("子代理已经执行完“release”，结果已经提交到这个会话。".to_owned())
    );
}

#[tokio::test]
async fn a_refusal_is_reported_to_the_user_and_the_body_is_not_run_twice() {
    let runner = FakeRunner::with(Err(SubtaskError::Rejected(
        "the agent type is unknown".to_owned(),
    )));
    let execution = decided(Some(runner.as_ref()), Some("session-1"), true).await;
    assert_eq!(
        execution,
        Execution::HandedOver(
            "无法把“release”交给子代理执行：the subagent could not be started: the agent type is unknown。".to_owned()
        )
    );
}

#[tokio::test]
async fn without_a_runner_a_forked_body_runs_in_the_conversation_with_a_notice() {
    let execution = decided(None, Some("session-1"), true).await;
    assert!(matches!(execution, Execution::Inline(content) if content.ends_with("Ship it.")));
}
