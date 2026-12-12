//! 服务端启动后，execution-plans 插件已经挂载：两个目标工具登记到了真实工具运行时，模型才能
//! 查看目标和声明完成。本文件只检查这两个工具；业务接口是否发布、命令和路由是否登记，由
//! execution-plans 自己的装配测试覆盖。

use core_bootstrap::LocalService;
use std::sync::Arc;
use std::time::Duration;
use tool_execution_contracts::{ToolAccessPolicy, ToolCatalog, ToolName};

/// 启动后两个目标工具在真实工具目录里可查。
///
/// `serve_inner` 在 HTTP 服务发布之后挂载 execution-plans 插件，所以服务开始对外提供后，
/// `get_goal` 和 `update_goal` 必须能在真实工具目录里按名查到。
#[tokio::test]
async fn startup_registers_the_goal_tools() {
    let directory = tempfile::tempdir().unwrap();
    let service = LocalService::open(
        &directory.path().canonicalize().unwrap(),
        "127.0.0.1:0".parse().unwrap(),
        "local-execution-plans-test",
    )
    .await
    .unwrap();
    // 句柄在服务启动前就能取到；运行时的服务槽在 `serve_until` 期间发布。
    let handle = service
        .tool_runtime()
        .expect("the server mounts the tool runtime");
    let catalog = Arc::clone(&handle.service);
    let authority = Arc::clone(&handle.authority);
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let serving = tokio::spawn(async move {
        service
            .serve_until(async move {
                let _ = stopped.await;
            })
            .await
    });

    let access = ToolAccessPolicy::new(
        authority
            .caller("agent".into(), "session".into(), vec![])
            .unwrap(),
        authority.root_scope(),
        None,
        Default::default(),
    )
    .unwrap();
    let names = ["get_goal", "update_goal"];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let mut missing = names.to_vec();
    while !missing.is_empty() {
        missing.retain(|name| {
            let found = catalog
                .lookup(&ToolName::new(*name).unwrap(), &access)
                .expect("the tool catalog answers");
            found.is_none()
        });
        if missing.is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "goal tools are not registered after startup: {missing:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let _ = stop.send(());
    serving.await.unwrap().unwrap();
}
