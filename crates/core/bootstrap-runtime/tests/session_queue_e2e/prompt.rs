//! 不依赖压缩命令的 Prompt 专项 E2E。
use super::{Host, json, model};

/// 首次提交和回到 Idle 后的再次提交都只发状态事件，公开队列始终为空。
#[test]
fn idle_prompts_start_without_queue_events() -> std::io::Result<()> {
    Host::run(async |mut host| {
        let mut previous = None;
        for (index, text) in ["idle-first", "idle-again"].into_iter().enumerate() {
            let run = host.start_next_run(text).await;
            assert_ne!(previous.as_ref(), Some(&run));
            assert_eq!(host.status("busy").await.unwrap(), run);
            let view = host.request("GET", "queue", json!(null), 200).await;
            assert_eq!(view["items"], json!([]));
            host.answer(text).await;
            host.states(&["busy", "idle"].repeat(index + 1)).await;
            previous = Some(run);
        }
        host.shutdown().await;
    })
}

/// 权限等待不结束 Run；拒绝工具后恢复同一 Run，模型回复后才允许 Idle。
#[test]
fn permission_wait_resumes_the_same_run() -> std::io::Result<()> {
    Host::run(async |mut host| {
        let (run, ask) = host.ask_to_write().await;
        host.states(&["busy", "requires_action"]).await;
        assert_eq!(host.status("requires_action").await.unwrap(), run);
        host.reject_write(&ask).await;
        host.states(&["busy", "requires_action", "busy"]).await;
        let reply = host.inspect_turn(&["permission-check"], &[]).await;
        assert_eq!(host.status("busy").await.unwrap(), run);
        reply.send(None).unwrap();
        host.states(&["busy", "requires_action", "busy", "idle"])
            .await;
        host.status("idle").await;
        host.assert_no_write();
        host.shutdown().await;
    })
}

/// 未定向中断保留已领未写的插队输入，不能被后到的不同配置输入越过。
#[test]
fn abort_requeues_unwritten_steer_before_next_run() -> std::io::Result<()> {
    Host::run(async |mut host| {
        let (old, held) = host.start_prompt("abort-in-flight").await;
        let steer = host.submit("restore-steer", Some(false)).await;
        host.snapshot(&[&steer]).await;
        let next = host
            .submit_body(json!({
                "parts":[{"type":"text","text":"restore-next"}],"model":model(),
                "queued":true,"append_system_prompt":"different configuration"
            }))
            .await;
        host.snapshot(&[&steer, &next]).await;
        let view = host.request("GET", "queue", json!(null), 200).await;
        assert_eq!(view["items"][0]["status"], "running");
        assert_eq!(view["items"][1]["status"], "pending");
        assert_eq!(
            host.request("POST", "abort", json!({}), 200).await["aborted"],
            true
        );
        host.aborted().await;
        drop(held);
        host.consumed(&steer, "restore-steer").await;
        host.snapshot(&[&next]).await;
        let reply = host
            .inspect_turn(&["restore-steer"], &["restore-next"])
            .await;
        let second = host.status("busy").await.unwrap();
        assert_ne!(second, old);
        reply.send(None).unwrap();
        host.consumed(&next, "restore-next").await;
        host.snapshot(&[]).await;
        let reply = host.hold("restore-next").await;
        assert_ne!(host.status("busy").await.unwrap(), second);
        reply.send(None).unwrap();
        host.finish(3).await;
    })
}

/// 忙时 TUI 发送的 1+1 和省略 queued、显式 false 的输入一起进入同一 Run 的下一 Turn。
#[test]
fn steers_are_consumed_once_in_the_same_run() -> std::io::Result<()> {
    Host::run(async |mut host| {
        let (run, turn) = host.start_prompt("steer-root").await;
        let one = host
            .submit_body(json!({
                "parts":[{"type":"text","text":"1+1"}],
                "queued":true,"input_type":"prompt","shell_mode":false
            }))
            .await;
        host.snapshot(&[&one]).await;
        let two = host.submit("steer-alpha", None).await;
        host.snapshot(&[&one, &two]).await;
        let three = host.submit("steer-beta", Some(false)).await;
        host.snapshot(&[&one, &two, &three]).await;
        let view = host.request("GET", "queue", json!(null), 200).await;
        assert_eq!(view["items"][0]["status"], "running");
        assert_eq!(view["items"][1]["status"], "running");
        assert_eq!(view["items"][2]["status"], "running");
        turn.tool("Glob", json!({"pattern":"queue-fixture-*.txt"}));
        let texts = ["1+1", "steer-alpha", "steer-beta"];
        let reply = host.inspect_turn(&texts, &[]).await;
        host.batch(&[&one, &two, &three], &texts).await;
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
        let next = host
            .submit_body(json!({
                "parts":[{"type":"text","text":"barrier-next"}],"model":model(),
                "input_type":"command","queued":true
            }))
            .await;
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
        assert_eq!(
            host.request("POST", "abort", json!({}), 200).await["aborted"],
            false
        );
        host.finish(2).await;
    })
}
