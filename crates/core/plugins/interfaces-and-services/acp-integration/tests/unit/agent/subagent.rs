use super::*;
use core_runtime_services::acp::{AcpEventStream, AcpKernel, AcpOperation};
use futures_util::{future::BoxFuture, stream};
use std::{io, sync::Arc};
use tokio::sync::mpsc;

struct Kernel;
impl AcpKernel for Kernel {
    fn call(&self, op: AcpOperation, _: Value) -> BoxFuture<'_, io::Result<Value>> {
        Box::pin(async move {
            Ok(if op == AcpOperation::SessionCreate {
                json!({"id":"s"})
            } else {
                Value::Null
            })
        })
    }
    fn events(&self) -> AcpEventStream<'_> {
        stream::pending().boxed()
    }
}

#[tokio::test]
async fn main_stream_resumes_subagent_tools_after_eof_or_error() {
    for end in [vec![], vec![Err(io::Error::other("disconnected"))]] {
        let (tx, mut updates) = mpsc::channel(8);
        let agent = Agent::new(Arc::new(Kernel), true, "test", tx);
        agent
            .open("session/new", &json!({"cwd":"/project"}))
            .await
            .unwrap();
        let args = json!({"sessionId":"s","prompt":[{"type":"text","text":"start"}]});
        let prompt = agent.request("session/prompt", &args);
        tokio::pin!(prompt);
        assert!(futures_util::poll!(&mut prompt).is_pending());
        let event = json!({"type":"message.part.updated","properties":{"sessionID":"s","part":{"agent_id":"child","type":"tool","callID":"tool","tool":"Read","state":{"status":"running","input":{}}}}});
        agent.event(event.clone()).await;
        assert!(updates.try_recv().is_err());
        let failed = !end.is_empty();
        agent.subagent(json!({"_cac_sessionId":"s","task_id":"child-task","tool_use_id":"parent","agent_type":"worker","message":{"message":{"content":[{"type":"tool_use","id":"in-flight","name":"Read","input":{}}]}}})).await;
        let started = updates.try_recv().unwrap();
        agent.forward_subagents(stream::iter(end).boxed()).await;
        let mut terminal = event.clone();
        terminal["properties"]["part"]["callID"] = json!("in-flight");
        terminal["properties"]["part"]["state"] = if failed {
            json!({"status":"error","error":"read failed"})
        } else {
            json!({"status":"completed","output":"done"})
        };
        agent.event(terminal).await;
        let finished = updates.try_recv().unwrap();
        assert_eq!(finished["method"], "_subagent/update");
        for key in ["taskId", "toolCallId", "agentType", "sessionId"] {
            assert_eq!(finished["params"][key], started["params"][key]);
        }
        assert_eq!(finished["params"]["update"]["toolCallId"], "in-flight");
        assert_eq!(
            finished["params"]["update"]["status"],
            if failed { "failed" } else { "completed" }
        );
        agent.event(event).await;
        assert_eq!(
            updates.try_recv().unwrap()["params"]["update"]["toolCallId"],
            "tool"
        );
    }
}

#[tokio::test]
async fn native_child_stream_routes_only_assistant_output_and_deduplicates_snapshots() {
    let (tx, mut updates) = mpsc::channel(16);
    let agent = Agent::new(Arc::new(Kernel), false, "test", tx);
    agent
        .open("session/new", &json!({"cwd":"/project"}))
        .await
        .unwrap();
    let event = |kind: &str, id: &str, mut p: Value| {
        p["sessionID"] = json!(id);
        json!({"type":kind,"properties":p})
    };
    agent.project_child_event(&event("task.started","s",json!({"task_id":"child","task_type":"local_agent","tool_use_id":"parent-call","agent_type":"worker"}))).await;
    let part = |message: &str, kind: &str, text: &str| {
        event(
            "message.part.updated",
            "child",
            json!({"part":{"id":kind,"type":kind,"messageID":message,"text":text}}),
        )
    };
    assert!(
        agent
            .project_child_event(&part("user", "text", "child input"))
            .await
    );
    agent
        .project_child_event(&event(
            "message.created",
            "child",
            json!({"info":{"id":"assistant","role":"assistant"}}),
        ))
        .await;
    agent
        .project_child_event(&part("assistant", "reasoning", "think"))
        .await;
    agent.project_child_event(&event("message.part.delta","child",json!({"field":"thinking","partID":"reasoning","messageID":"assistant","delta":"think"}))).await;
    agent
        .project_child_event(&event(
            "message.part.delta",
            "child",
            json!({"field":"text","partID":"text","messageID":"assistant","delta":"你好"}),
        ))
        .await;
    agent
        .project_child_event(&part("assistant", "text", "你好!"))
        .await;
    for status in ["running", "running", "completed"] {
        agent.project_child_event(&event("message.part.updated","child",json!({"part":{"type":"tool","tool":"Read","callID":"read","state":{"status":status,"input":{"file_path":"/project/sample"},"output":"fixture"}}}))).await;
    }
    for (kind, text) in [
        ("agent_thought_chunk", "think"),
        ("agent_message_chunk", "你好"),
        ("agent_message_chunk", "!"),
        ("tool_call", ""),
        ("tool_call_update", ""),
    ] {
        let frame = updates.try_recv().unwrap();
        assert_eq!(frame["method"], "_subagent/update");
        let p = &frame["params"];
        assert_eq!(
            (&p["sessionId"], &p["taskId"], &p["toolCallId"]),
            (&json!("s"), &json!("child"), &json!("parent-call"))
        );
        assert_eq!(p["update"]["sessionUpdate"], kind);
        if !text.is_empty() {
            assert_eq!(p["update"]["content"]["text"], text);
        }
        if kind == "tool_call_update" {
            assert_eq!(p["update"]["status"], "completed");
            assert!(p["update"].to_string().contains("fixture"));
        }
    }
    assert!(updates.try_recv().is_err());
    agent
        .project_child_event(&event("task.notification", "s", json!({"task_id":"child"})))
        .await;
    assert!(
        !agent
            .project_child_event(&part("assistant", "text", "late"))
            .await
    );
}
