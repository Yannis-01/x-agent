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
    Started(String),
    Completed(String),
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
                let started = seen.clone();
                ctx.on(Listener::<LlmReplyStartedEvent>::observer_sync(
                    move |_, event| {
                        record(
                            &started,
                            &event,
                            SeenPayload::Started(event.properties.message_id.clone()),
                        );
                        Ok(())
                    },
                ))
                .unwrap();
                let completed = seen.clone();
                ctx.on(Listener::<LlmReplyCompletedEvent>::observer_sync(
                    move |_, event| {
                        record(
                            &completed,
                            &event,
                            SeenPayload::Completed(event.properties.message_id.clone()),
                        );
                        Ok(())
                    },
                ))
                .unwrap();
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
    assert_eq!(
        seen.iter()
            .map(|event| event.payload.clone())
            .collect::<Vec<_>>(),
        [
            SeenPayload::Started(MESSAGE_ID.into()),
            SeenPayload::Block,
            SeenPayload::Delta("hello ".into()),
            SeenPayload::Delta("world".into()),
            SeenPayload::Block,
            SeenPayload::Completed(MESSAGE_ID.into()),
        ]
    );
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
    use SeenPayload::*;
    let turn = [
        Started(MESSAGE_ID.into()),
        Block,
        Delta("let me ".into()),
        Delta("think".into()),
        Block,
        Delta(r#"{"text":"#.into()),
        Block,
        Completed(MESSAGE_ID.into()),
        ToolCompleted("a".into()),
    ];
    assert!(
        seen.iter()
            .all(|event| event.public && event.session.as_deref() == Some("s"))
    );
    assert_eq!(
        seen.into_iter()
            .map(|event| event.payload)
            .collect::<Vec<_>>(),
        [turn.clone(), turn].concat()
    );
}

#[tokio::test]
async fn first_delta_announces_a_headerless_reply_before_publication() {
    let seen = run_public(stream_without_block_start).await;
    let SeenPayload::Started(id) = &seen[0].payload else {
        panic!("the reply must start before its first delta: {seen:?}");
    };
    assert!(!id.is_empty());
    assert_eq!(
        seen.iter()
            .map(|event| event.payload.clone())
            .collect::<Vec<_>>(),
        [
            SeenPayload::Started(id.clone()),
            SeenPayload::Delta("甲".into()),
            SeenPayload::Delta("乙".into()),
            SeenPayload::Block,
            SeenPayload::Block,
            SeenPayload::Completed(id.clone()),
        ]
    );
}
