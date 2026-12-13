//! 禁用任务运行时桩的形状：能力探测是降级信号，登记与其余请求都是稳定拒绝。
//!
//! 这些用例直接驱动桩实现（它不是公开业务类型），因此通过
//! `src/ports/disabled_task_runtime.rs` 里的 `#[cfg(test)]` + `#[path]` 入口挂进 lib 测试目标。
//!
//! 这里只钉住“关掉后台能力时调用方看到什么”，不重复契约 crate 自己的端口形状测试：桩的全部
//! 价值是**永远不给假成功**——不返回伪造句柄、不返回伪造输出引用，调用方据此降级。

use super::*;

use std::sync::Arc;

use agent_coordination_contracts::ports::{
    CancelOrigin, TaskId, TaskProgress, TaskRegistration, TaskRuntimePort, TaskTerminalResult,
    TaskTerminalStatus,
};

#[test]
fn the_disabled_runtime_reports_itself_unavailable() {
    // 两个构造入口行为一致：装配方按构造器风格写，测试按 `Default` 写，不能只有一种给降级信号。
    let constructed: DisabledTaskRuntime = Default::default();
    assert!(!DisabledTaskRuntime::new().is_available());
    assert!(!constructed.is_available());
}

#[test]
fn the_disabled_runtime_refuses_registration_without_a_receipt() {
    // 拒绝登记即不返回回执：没有伪造的任务编号，也没有伪造的输出位置。
    assert_eq!(
        DisabledTaskRuntime::new()
            .register(TaskRegistration::default(), None)
            .unwrap_err(),
        TaskError::Unavailable
    );
}

#[test]
fn the_disabled_runtime_refuses_progress_and_settlement() {
    let runtime = DisabledTaskRuntime::new();
    let handle = TaskHandle {
        task_id: TaskId::new("task-1"),
    };

    assert_eq!(
        runtime
            .progress(
                &handle,
                TaskProgress {
                    round: 1,
                    last_tool: None,
                },
            )
            .unwrap_err(),
        TaskError::Unavailable
    );
    assert_eq!(
        runtime
            .finish(
                &handle,
                TaskTerminalResult {
                    status: TaskTerminalStatus::Completed,
                    summary: None,
                    usage: None,
                },
            )
            .unwrap_err(),
        TaskError::Unavailable
    );
    assert_eq!(
        runtime
            .stop(&handle.task_id, CancelOrigin::Parent)
            .unwrap_err(),
        TaskError::Unavailable
    );
}

#[test]
fn the_disabled_runtime_can_be_shared_as_a_port_object() {
    // 对象安全是装配前提：插件把实现放进 `Arc<dyn TaskRuntimePort>` 供任意一层持有。
    let port: Arc<dyn TaskRuntimePort> = Arc::new(DisabledTaskRuntime::new());
    assert!(!port.is_available());
    assert_eq!(
        port.register(TaskRegistration::default(), None)
            .unwrap_err(),
        TaskError::Unavailable
    );
}
