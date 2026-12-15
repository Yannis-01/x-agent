//! 验证 Loop 发布的公开领域事件的外层：可见性为公开、会话标识齐全。
//!
//! 归属解析和落盘由总线在接收侧完成，运行时不再持有事件作用域；这里只确认
//! 发布的事实带够接收侧所需的信息。

use super::*;

use agent_runtime_contracts::services::execution_and_scheduling::events::{
    EventEnvelope, EventVisibility, ToolCallCompletedEvent,
};
use cordis_plugin_sdk::Listener;

/// 监听器记录的一条公开事件外层。
#[derive(Clone, Debug, PartialEq)]
struct SeenEnvelope {
    payload: SeenPayload,
    uuid: String,
    public: bool,
    session: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum SeenPayload {
    Delta(String),
    Block,
    ToolCompleted(String),
}

fn record<P>(sink: &Arc<Mutex<Vec<SeenEnvelope>>>, event: &EventEnvelope<P>, payload: SeenPayload) {
    sink.lock().unwrap().push(SeenEnvelope {
        payload,
        uuid: event.uuid.clone(),
        public: event.visibility == EventVisibility::Public,
        session: event.session_id.clone(),
    });
}

async fn run_public(chunks: fn() -> Vec<Chunk>) -> Vec<SeenEnvelope> {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let seen: Arc<Mutex<Vec<SeenEnvelope>>> = Arc::default();
    let owner = runtime
        .context()
        .inject("test.public-events", InjectSpec::none(), {
            let seen = seen.clone();
            move |ctx| {
                let chunk_sink = seen.clone();
                ctx.on(Listener::<LlmChunkReceivedEvent>::observer_sync(
                    move |_, event| {
                        record(
                            &chunk_sink,
                            &event,
                            SeenPayload::Delta(event.properties.chunk.clone()),
                        );
                        Ok(())
                    },
                ))
                .unwrap();
                let block_sink = seen.clone();
                ctx.on(Listener::<LlmBlockReceivedEvent>::observer_sync(
                    move |_, event| {
                        record(&block_sink, &event, SeenPayload::Block);
                        Ok(())
                    },
                ))
                .unwrap();
                let tool_sink = seen.clone();
                ctx.on(Listener::<ToolCallCompletedEvent>::observer_sync(
                    move |_, event| {
                        record(
                            &tool_sink,
                            &event,
                            SeenPayload::ToolCompleted(event.properties.call_id.clone()),
                        );
                        Ok(())
                    },
                ))
                .unwrap();
                async { Ok::<(), std::io::Error>(()) }
            }
        })
        .await
        .unwrap();
    owner.ready().await.unwrap();
    publish_model(&runtime, model_with(chunks)).await;
    loop_services::publish_session_backed_context(&runtime).await;
    let (ctx, _fiber) = loop_context(
        &runtime,
        InjectSpec::none()
            .require::<LlmRuntimeService>()
            .require::<loop_services::ContextService>()
            .require::<loop_services::SessionService>(),
    )
    .await;
    let input = limited(turn_cap());
    LoopEngine::new()
        .with_plugin_ctx(ctx)
        .create(input)
        .unwrap()
        .run()
        .await;
    std::mem::take(&mut *seen.lock().unwrap())
}

#[tokio::test]
async fn published_reply_events_carry_public_visibility_and_the_session() {
    let seen = run_public(text_stream).await;
    let deltas: Vec<_> = seen
        .iter()
        .filter_map(|event| match &event.payload {
            SeenPayload::Delta(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, ["hello ", "world"]);
    assert!(seen.iter().any(|event| event.payload == SeenPayload::Block));
    assert!(
        seen.iter()
            .all(|event| event.public && event.session.as_deref() == Some("s")),
        "every public event must carry the session: {seen:?}"
    );
    assert!(
        seen.iter()
            .map(|event| event.uuid.as_str())
            .collect::<std::collections::HashSet<_>>()
            .len()
            == seen.len(),
        "event identities must be distinct: {seen:?}"
    );
}

#[tokio::test]
async fn tool_completion_is_published_as_a_public_domain_event() {
    let seen = run_public(reasoning_and_tool_stream).await;
    assert!(
        seen.iter().any(|event| {
            matches!(&event.payload, SeenPayload::ToolCompleted(id) if id == "a")
                && event.public
                && event.session.as_deref() == Some("s")
        }),
        "tool completion must appear among public events: {seen:?}"
    );
}
