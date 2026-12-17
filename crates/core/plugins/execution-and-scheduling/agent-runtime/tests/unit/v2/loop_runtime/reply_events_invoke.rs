//! 回复事件发布器的父消息标签与可见性：父消息身份在构造信封前从共享索引取好，
//! 写进外层标签；索引缺席或没有观察到父消息时不写标签。

use super::*;
use cordis_plugin_sdk::{InjectSpec, Listener, PluginRunContext, Runtime};

/// 一条被观察到的回复开始事件外层。
struct SeenReply {
    public: bool,
    session: Option<String>,
    parent: Option<String>,
}

/// 取一个可发布事件的插件上下文；用监听器捕获回复开始事件。
async fn reply_harness() -> (
    PluginRunContext,
    std::sync::Arc<std::sync::Mutex<Vec<SeenReply>>>,
) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let seen: std::sync::Arc<std::sync::Mutex<Vec<SeenReply>>> = std::sync::Arc::default();
    let (send, receive) = tokio::sync::oneshot::channel();
    let send = std::sync::Mutex::new(Some(send));
    let seen_for_listener = seen.clone();
    runtime
        .context()
        .inject(
            "test.reply-emitter",
            InjectSpec::none(),
            move |ctx: PluginRunContext| {
                let seen = seen_for_listener.clone();
                ctx.on(Listener::<ev::LlmReplyStartedEvent>::observer_sync(
                    move |_, event| {
                        seen.lock().unwrap().push(SeenReply {
                            public: event.visibility == ev::EventVisibility::Public,
                            session: event.session_id.clone(),
                            parent: event
                                .meta
                                .tags
                                .as_ref()
                                .and_then(|tags| tags.get(REPLY_PARENT_TAG).cloned()),
                        });
                        Ok(())
                    },
                ))
                .unwrap();
                send.lock().unwrap().take().unwrap().send(ctx).ok().unwrap();
                async { Ok::<(), std::io::Error>(()) }
            },
        )
        .await
        .unwrap()
        .ready()
        .await
        .unwrap();
    (receive.await.unwrap(), seen)
}

fn start_chunk() -> Chunk {
    Chunk::Start(BlockHeader {
        attempt_id: 1,
        message_id: Some("msg-1".into()),
        model_request_id: None,
        generation: None,
        resolved_model_id: "m".into(),
        resolved_model_name: None,
        logical_model_id: None,
        logical_model_name: None,
    })
}

#[tokio::test]
async fn reply_started_carries_the_parent_message_tag() {
    let (ctx, seen) = reply_harness().await;
    let parents = ReplyParents::shared();
    parents.note("s", "user-1");
    let mut emitter = ReplyEventEmitter::new(
        &ctx,
        SessionId::from("s"),
        RunId::new("run-1"),
        TurnId::from("t"),
        ReplyModel::default(),
        Some(parents),
    );
    emitter.on_chunk(&start_chunk()).await;

    let events = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(events.len(), 1, "the announcement publishes one event");
    assert!(events[0].public);
    assert_eq!(events[0].session.as_deref(), Some("s"));
    assert_eq!(events[0].parent.as_deref(), Some("user-1"));
}

#[tokio::test]
async fn reply_started_without_a_parent_leaves_the_tag_absent() {
    let (ctx, seen) = reply_harness().await;
    // 索引在场但本会话还没有观察到用户或工具结果消息：没有标签，读侧按 parentID 为 null 输出。
    let mut emitter = ReplyEventEmitter::new(
        &ctx,
        SessionId::from("s"),
        RunId::new("run-1"),
        TurnId::from("t"),
        ReplyModel::default(),
        Some(ReplyParents::shared()),
    );
    emitter.on_chunk(&start_chunk()).await;

    let events = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].parent, None);

    // 索引缺席（宿主未装配公开映射）时同样没有标签。
    let mut emitter = ReplyEventEmitter::new(
        &ctx,
        SessionId::from("s"),
        RunId::new("run-1"),
        TurnId::from("t"),
        ReplyModel::default(),
        None,
    );
    emitter.on_chunk(&start_chunk()).await;
    let events = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].parent, None);
}
