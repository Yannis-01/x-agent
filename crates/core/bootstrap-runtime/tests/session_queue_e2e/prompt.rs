//! 不依赖压缩命令的 Prompt 专项 E2E。
use super::{Host, json};

/// 省略 queued 与显式 false 都在下一 Turn 注入，不拆成两个 Run 或两次确认。
#[test]
fn steers_are_consumed_once_in_the_same_run() -> std::io::Result<()> {
    Host::run(async |mut host| {
        let (run, turn) = host.start_prompt("steer-root").await;
        let one = host.submit("steer-alpha", None).await;
        host.snapshot(&[&one]).await;
        let two = host.submit("steer-beta", Some(false)).await;
        host.snapshot(&[&one, &two]).await;
        let view = host.request("GET", "queue", json!(null), 200).await;
        assert_eq!(view["items"][0]["status"], "running");
        assert_eq!(view["items"][1]["status"], "running");
        turn.tool("Glob", json!({"pattern":"queue-fixture-*.txt"}));
        let reply = host.inspect_turn(&["steer-alpha", "steer-beta"], &[]).await;
        host.batch(&[&one, &two], &["steer-alpha", "steer-beta"])
            .await;
        host.snapshot(&[]).await;
        assert_eq!(host.status("busy").await.unwrap(), run);
        reply.send(None).unwrap();
        host.finish(1).await;
    })
}

/// 显式 NextRun 是 FIFO 边界，后到的 Steer 不得越过它进入旧 Run。
#[test]
fn steer_cannot_skip_a_next_run_prompt() -> std::io::Result<()> {
    Host::run(async |mut host| {
        let (old, turn) = host.start_prompt("barrier-root").await;
        let next = host.prompt("barrier-next").await;
        host.snapshot(&[&next]).await;
        let later = host.submit("barrier-later", Some(false)).await;
        host.snapshot(&[&next, &later]).await;
        turn.tool("Glob", json!({"pattern":"queue-fixture-*.txt"}));
        let reply = host
            .inspect_turn(&["barrier-root"], &["barrier-next", "barrier-later"])
            .await;
        assert_eq!(host.status("busy").await.unwrap(), old);
        reply.send(None).unwrap();
        host.consumed(&next, "barrier-next").await;
        host.snapshot(&[&later]).await;
        host.consumed(&later, "barrier-later").await;
        host.snapshot(&[]).await;
        let reply = host
            .inspect_turn(&["barrier-next", "barrier-later"], &[])
            .await;
        assert_ne!(host.status("busy").await.unwrap(), old);
        reply.send(None).unwrap();
        host.finish(2).await;
    })
}

/// 活动 Run 中断只影响当前输入，旧 RunId 不能误伤后继，Idle 时中断返回 false。
#[test]
fn abort_preserves_queued_prompt_and_rejects_stale_run() -> std::io::Result<()> {
    Host::run(async |mut host| {
        let (old, held) = host.start_prompt("cancel-root").await;
        let queued = host.prompt("cancel-survivor").await;
        host.snapshot(&[&queued]).await;
        host.abort_run(&old, 200).await;
        host.aborted().await;
        drop(held);
        host.consumed(&queued, "cancel-survivor").await;
        host.snapshot(&[]).await;
        let reply = host.hold("cancel-survivor").await;
        host.states(&["busy", "idle", "busy"]).await;
        let active = host.status("busy").await.unwrap();
        assert_ne!(active, old);
        host.abort_run(&old, 409).await;
        assert_eq!(host.status("busy").await.unwrap(), active);
        reply.send(None).unwrap();
        host.states(&["busy", "idle", "busy", "idle"]).await;
        host.status("idle").await;
        assert_eq!(host.request("POST", "abort", json!({}), 200).await, false);
        host.finish(2).await;
    })
}
