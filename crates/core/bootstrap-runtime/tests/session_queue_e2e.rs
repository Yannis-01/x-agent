//! 通过真实 Runtime V2 的 HTTP 和工作区 SSE 验证排队、唤醒与互斥。
#[path = "session_queue_e2e/host.rs"]
mod host;
#[path = "session_queue_e2e/prompt.rs"]
mod prompt;
use host::{Host, model};
use serde_json::json;

/// 已就绪的命令不放行 Prompt；撤销命令后只确认仍在队列里的输入。
#[test]
fn ready_compact_blocks_prompts_until_removed() -> std::io::Result<()> {
    Host::run(async |mut host| {
        let compact = host.enqueue_compact().await;
        for _ in 0..2 {
            let view = host.request("GET", "queue", json!(null), 200).await;
            assert_eq!(view["readyCommand"], compact);
        }
        host.consumed(&compact, "/compact").await;
        assert_eq!(host.request("POST", "abort", json!({}), 200).await, false);
        let one = host.prompt("first").await;
        host.snapshot(&[&one]).await;
        let two = host.prompt("second").await;
        host.snapshot(&[&one, &two]).await;
        host.remove(&one).await;
        host.snapshot(&[&two]).await;
        host.assert_no_call();
        host.remove(&compact).await;
        host.consumed(&two, "second").await;
        host.snapshot(&[]).await;
        host.answer("second").await;
        host.finish(1).await;
    })
}

/// P1 运行时依次受理 P2、Compact、P3。按客户端收到的实际顺序验证命令屏障。
#[test]
fn prompts_cannot_cross_manual_compaction() -> std::io::Result<()> {
    Host::run(async |mut host| {
        let one = host.prompt("P1").await;
        host.snapshot(&[&one]).await;
        host.consumed(&one, "P1").await;
        host.snapshot(&[]).await;
        let first = host.hold("P1").await;
        let two = host.prompt("P2").await;
        host.snapshot(&[&two]).await;
        let compact = host.enqueue_compact().await;
        host.snapshot(&[&two, &compact]).await;
        let three = host.prompt("P3").await;
        host.snapshot(&[&two, &compact, &three]).await;
        host.request("POST", "summarize", model(), 409).await;
        first.send(None).unwrap();
        host.consumed(&two, "P2").await;
        host.snapshot(&[&compact, &three]).await;
        host.answer("P2").await;
        host.consumed(&compact, "/compact").await;
        host.snapshot(&[&three]).await;
        let view = host.request("GET", "queue", json!(null), 200).await;
        assert_eq!(view["readyCommand"], compact);
        host.assert_no_call();
        let summary = host.summarize().await;
        assert_eq!(summary["result"], "ok");
        assert_eq!(summary["trigger"], "manual");
        assert!(!summary["summaryText"].as_str().unwrap().is_empty());
        host.compacted(&summary).await;
        host.consumed(&three, "P3").await;
        host.snapshot(&[]).await;
        host.answer("P3").await;
        host.finish(3).await;
    })
}

/// v1 已经回执但模型尚未回复时，Abort 必须命中命令；结束事件先于后继消费。
#[test]
fn abort_running_v1_compact_releases_prompt_after_ended() -> std::io::Result<()> {
    Host::run(async |mut host| {
        let one = host.prompt("before-cancel").await;
        host.snapshot(&[&one]).await;
        host.consumed(&one, "before-cancel").await;
        host.snapshot(&[]).await;
        let first = host.hold("before-cancel").await;
        let compact = host.enqueue_compact().await;
        host.snapshot(&[&compact]).await;
        first.send(None).unwrap();
        host.consumed(&compact, "/compact").await;
        host.snapshot(&[]).await;
        host.summarize_v1().await;
        let started = host.compaction_started().await;
        let summary = host.hold("before-cancel").await;
        let trace = host.hold("before-cancel").await;
        host.request("POST", "summarize", model(), 409).await;
        let pending = host.prompt("after-cancel").await;
        host.snapshot(&[&pending]).await;
        assert_eq!(host.request("POST", "abort", json!({}), 200).await, true);
        let ended = host.compaction_ended(&started).await;
        assert!(ended["summaryText"].is_null());
        assert_eq!(ended["text"], "");
        drop((summary, trace));
        host.consumed(&pending, "after-cancel").await;
        host.snapshot(&[]).await;
        host.answer("after-cancel").await;
        host.finish(2).await;
    })
}
