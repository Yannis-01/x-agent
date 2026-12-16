//! 准入 waterfall：订阅方可以拒绝、改写生效配置，钩子故障按失败关闭处理。

use agent_runtime_contracts::execution_and_scheduling::*;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::Listener;
use core_contracts::SessionId;

mod support;
use support::gated::Fixture;

fn model(name: &str) -> Option<ModelRef> {
    Some(ModelRef::new("provider", name))
}

/// 订阅方拒绝这一次输入：受理失败，实例配置不变。
#[tokio::test]
async fn a_subscriber_can_reject_the_input() {
    let fixture = Fixture::start(true).await;
    fixture
        .ctx
        .on::<ev::AgentInputAdmissionWaterfall>(Listener::around(
            |_, admission: ev::AgentInputAdmission, next| {
                Box::pin(async move {
                    if admission.requested.presenter.model == model("model-b") {
                        return Ok(Err(AgentError::AgentOptionsConflict));
                    }
                    next.run(admission).await
                })
            },
        ))
        .unwrap();

    let mut first = fixture.request("hello");
    first.agent_options.presenter.model = model("model-a");
    fixture.run_to_completion(first).await;

    let mut rejected = fixture.request("again");
    rejected.agent_options.presenter.model = model("model-b");
    assert_eq!(
        fixture.runtime.run_agent(rejected).await.unwrap_err(),
        AgentError::AgentOptionsConflict
    );
    assert_eq!(fixture.recorded().len(), 1);

    // 拒绝没有写回配置：同一模型的下一轮仍按原配置执行。
    let mut again = fixture.request("third");
    again.agent_options.presenter.model = model("model-a");
    fixture.run_to_completion(again).await;
    let recorded = fixture.recorded();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].agent_context.presenter.model, model("model-a"));
    fixture
        .runtime
        .shutdown(ShutdownMode::Graceful)
        .await
        .unwrap();
}

/// 监听器本身出错属于钩子故障：按失败关闭处理，不放行。
#[tokio::test]
async fn a_failing_subscriber_rejects_the_input() {
    let fixture = Fixture::start(true).await;
    // 准入只作用于已有实例：先正常建实例，再让第二次输入撞上钩子故障。
    fixture.run_to_completion(fixture.request("hello")).await;
    fixture
        .ctx
        .on::<ev::AgentInputAdmissionWaterfall>(Listener::around(
            |_, admission: ev::AgentInputAdmission, next| {
                Box::pin(async move {
                    if admission.requested.system_prompt == "fail" {
                        return Err(cordis_plugin_sdk::CallbackError::new("boom"));
                    }
                    next.run(admission).await
                })
            },
        ))
        .unwrap();

    let mut request = fixture.request("again");
    request.agent_options.system_prompt = "fail".into();
    assert_eq!(
        fixture.runtime.run_agent(request).await.unwrap_err(),
        AgentError::InstanceFaulted
    );
    assert_eq!(
        fixture.recorded().len(),
        1,
        "a failed admission must not start another run"
    );
    fixture
        .runtime
        .shutdown(ShutdownMode::Graceful)
        .await
        .unwrap();
}

/// 准入载荷携带调用方的继承树结构事实；它只是观察值，不改变准入结果。
#[tokio::test]
async fn the_admission_payload_carries_the_caller_tree() {
    use std::sync::{Arc, Mutex};

    let fixture = Fixture::start(true).await;
    let mut parent = fixture.request("parent");
    parent.agent_options.agent_id = "agent-a".into();
    parent.agent_options.agent_name = "alpha".into();
    fixture.run_to_completion(parent).await;

    // 子代理以已登记的 A 为父；创建路径不派发准入，第二条输入才会走到 waterfall。
    let mut child = RunAgentRequest::new(
        "child".into(),
        Prompt::text("child"),
        AgentOptions::new("agent-b".into(), "beta"),
    );
    child.agent_options.parent_agent_id = Some("agent-a".into());
    let child_receipt = fixture.runtime.run_agent(child).await.unwrap();
    fixture
        .runtime
        .get(&SessionId::from("child"))
        .unwrap()
        .wait(child_receipt.submission_id)
        .await
        .unwrap();

    let seen = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&seen);
    fixture
        .ctx
        .on::<ev::AgentInputAdmissionWaterfall>(Listener::around(
            move |_, admission: ev::AgentInputAdmission, next| {
                let sink = Arc::clone(&sink);
                Box::pin(async move {
                    *sink.lock().unwrap() = admission.caller_tree.clone();
                    next.run(admission).await
                })
            },
        ))
        .unwrap();

    let mut again = RunAgentRequest::new(
        "child".into(),
        Prompt::text("again"),
        AgentOptions::new("agent-b".into(), "beta"),
    );
    again.agent_options.parent_agent_id = Some("agent-a".into());
    let receipt = fixture.runtime.run_agent(again).await.unwrap();
    fixture
        .runtime
        .get(&SessionId::from("child"))
        .unwrap()
        .wait(receipt.submission_id)
        .await
        .unwrap();

    let tree = seen
        .lock()
        .unwrap()
        .clone()
        .expect("the instance was registered when its first input was accepted");
    assert_eq!(tree.agent_id.as_str(), "agent-a");
    assert!(!tree.is_current);
    let [current] = tree.children.as_slice() else {
        panic!("the parent has exactly one child: {tree:?}");
    };
    assert_eq!(current.agent_id.as_str(), "agent-b");
    assert!(current.is_current);
    fixture
        .runtime
        .shutdown(ShutdownMode::Graceful)
        .await
        .unwrap();
}
