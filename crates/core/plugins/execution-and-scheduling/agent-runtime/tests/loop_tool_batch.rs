//! 工具批次调度的集成测试：执行方式判定、结果归集顺序、取消结算和计数。

#[path = "support/tool_services.rs"]
mod tool_services;

use tool_services::FakeToolRuntime;

/// 占位：让替身先通过编译，后续任务补上全部场景。
#[tokio::test]
async fn placeholder_fake_compiles() {
    let fake = FakeToolRuntime::new();
    assert!(fake.events().is_empty());
}
