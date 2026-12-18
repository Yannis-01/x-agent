//! compact-prepare 的请求来源资格：子代理会话不预生成。

use super::*;
use context_management_contracts::session::ParentType;

/// SDV for 请求来源资格：子代理会话不预生成。
///
/// # Brief
/// 预备开关开启，token 数 140000，会话标记为子代理会话（带父会话）；发布轮次开始，断言引擎
/// 没有被调用；把会话改回普通会话后再发布轮次开始，断言引擎被调用 1 次。
#[tokio::test]
async fn subagent_sessions_do_not_prepare() {
    let _env = support::env_lock::env_lock();
    set_prepare_switch(true);
    let harness = harness(140_000_u64).await;
    harness.session.set_parent_type(Some(ParentType::Parent));

    turn_start(&harness.root, "t1");
    settle().await;
    assert!(
        harness.engine.generations().is_empty(),
        "a sub-agent session must not prepare a summary"
    );

    harness.session.set_parent_type(None);
    turn_start(&harness.root, "t2");
    assert!(wait_for_generations(&harness.engine, 1_usize).await);
}
