//! 沙箱业务插件的生命周期：挂载后监听工具执行事件，停止时等待在途调用结束。
pub mod support;

use cordis_plugin_sdk::{Plugin, PreparedPlugin, Runtime};
use std::{num::NonZeroUsize, sync::Arc};
use support::*;

fn config(max_in_flight: usize) -> codeagent_plugin_sandbox_orchestration::SandboxOrchestrationConfig {
    codeagent_plugin_sandbox_orchestration::SandboxOrchestrationConfig {
        env: Default::default(),
        output_limit_bytes: NonZeroUsize::new(4096).expect("nonzero"),
        max_in_flight: NonZeroUsize::new(max_in_flight).expect("nonzero"),
    }
}

#[test]
fn the_plugin_component_belongs_to_this_logical_plugin() {
    let descriptor = codeagent_plugin_sandbox_orchestration::Factory.descriptor();
    assert_eq!(descriptor.plugin_id, "sandbox_orchestration");
    // 工厂拒绝挂载属于其他逻辑插件的组件。
    assert!(codeagent_plugin_sandbox_orchestration::SandboxOrchestrationPlugin.name() == "codeagent.sandbox.orchestration");
}

#[tokio::test]
async fn the_plugin_mounts_and_retires_cleanly_without_sandbox_services() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let owner = runtime
        .context()
        .spawn(PreparedPlugin::prepare(
            codeagent_plugin_sandbox_orchestration::SandboxOrchestrationPlugin,
            config(4),
        )
        .unwrap())
        .await
        .unwrap();
    owner.dispose().await.unwrap();
}

#[tokio::test]
async fn calls_beyond_the_in_flight_limit_are_refused_without_waiting() {
    let calls = Arc::new(codeagent_plugin_sandbox_orchestration::state::InFlightCalls::new(1));
    let first = calls.admit().expect("the first call is admitted");
    assert!(calls.admit().is_none(), "the second call is refused while the first is in flight");
    drop(first);
    assert!(calls.admit().is_some(), "the slot is free again after the first call ends");
}

#[tokio::test]
async fn retiring_stops_new_calls_and_waits_for_the_one_in_flight() {
    let calls = Arc::new(codeagent_plugin_sandbox_orchestration::state::InFlightCalls::new(4));
    let held = calls.admit().expect("a call is admitted");
    let retiring = Arc::clone(&calls);
    let retired = tokio::spawn(async move { retiring.retire().await });
    // 在途调用结束之前，停止没有完成。
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(!retired.is_finished());
    assert!(calls.admit().is_none(), "no new call is admitted once retiring starts");
    drop(held);
    retired.await.unwrap();
}