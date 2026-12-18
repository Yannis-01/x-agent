//! 工具进度公开发布的验证：类型化领域事件带公开可见性与会话归属。
//!
//! 归属解析和落盘由总线接收侧完成，这里只确认发布的事实带够所需信息，
//! 以及缺少发布条件时如实跳过。

use super::*;
use agent_runtime_contracts::services::execution_and_scheduling::events as ev;
use cordis_plugin_sdk::{InjectSpec, Listener, Runtime};
use core_contracts::CallContext;
use std::sync::{Arc, Mutex};

/// 监听器记录的进度事实。
#[derive(Clone, Debug, PartialEq)]
struct SeenProgress {
    visibility: ev::EventVisibility,
    session: Option<String>,
    payload: ev::ToolCallProgress,
}

fn addressed_request() -> CallContext {
    let mut request = CallContext::new(
        "run-1".into(),
        "run-1".into(),
        std::time::Instant::now() + std::time::Duration::from_secs(5),
        "subject".into(),
    );
    request.session_id = Some("session".into());
    request.tool_message_id = Some("msg-1".into());
    request
}

fn fields() -> ProgressFields {
    ProgressFields {
        output: "new\n".into(),
        full_output: "old\nnew\n".into(),
        elapsed_time: 1.5,
        line_count: 2,
        byte_count: 8,
    }
}

fn runtime() -> Runtime {
    Runtime::new(tokio::runtime::Handle::current())
}

/// 在注入的插件上下文上登记进度监听，返回用于发布的根上下文和记录。
async fn host_progress_listener(
    runtime: &Runtime,
) -> (cordis_plugin_sdk::Context, Arc<Mutex<Vec<SeenProgress>>>) {
    let seen: Arc<Mutex<Vec<SeenProgress>>> = Arc::default();
    let sink = seen.clone();
    let context = runtime.context();
    let owner = context
        .inject(
            "test.progress-publication",
            InjectSpec::none(),
            move |ctx| {
                let sink = sink.clone();
                async move {
                    ctx.on(Listener::<ev::ToolCallProgressEvent>::observer_sync(
                        move |_, event| {
                            sink.lock().unwrap().push(SeenProgress {
                                visibility: event.visibility,
                                session: event.session_id.clone(),
                                payload: event.properties.clone(),
                            });
                            Ok(())
                        },
                    ))
                    .unwrap();
                    Ok::<(), std::io::Error>(())
                }
            },
        )
        .await
        .unwrap();
    owner.ready().await.unwrap();
    (context, seen)
}

#[test]
fn fields_are_read_from_the_tool_report() {
    let fields = ProgressFields::parse(&serde_json::json!({
        "output": "new\n",
        "fullOutput": "old\nnew\n",
        "elapsedTime": 1.5,
        "lineCount": 2,
        "byteCount": 8,
    }))
    .unwrap();
    assert_eq!(fields.output, "new\n");
    assert_eq!(fields.full_output, "old\nnew\n");
    assert_eq!(fields.elapsed_time, 1.5);
    assert_eq!(fields.line_count, 2);
    assert_eq!(fields.byte_count, 8);
}

#[test]
fn a_report_missing_one_of_the_five_fields_is_not_published() {
    for key in [
        "output",
        "fullOutput",
        "elapsedTime",
        "lineCount",
        "byteCount",
    ] {
        let mut delta = serde_json::json!({
            "output": "new\n",
            "fullOutput": "old\nnew\n",
            "elapsedTime": 1.5,
            "lineCount": 2,
            "byteCount": 8,
        });
        delta.as_object_mut().unwrap().remove(key);
        assert!(ProgressFields::parse(&delta).is_none(), "{key} is required");
    }
}

#[tokio::test]
async fn progress_is_published_as_a_public_domain_event() {
    let runtime = runtime();
    let (context, seen) = host_progress_listener(&runtime).await;
    let request = addressed_request();
    assert!(publish_progress(&context, &request, "call-1", &fields()));
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].visibility, ev::EventVisibility::Public);
    assert_eq!(seen[0].session.as_deref(), Some("session"));
    assert_eq!(seen[0].payload.session_id.as_str(), "session");
    assert_eq!(seen[0].payload.message_id, "msg-1");
    assert_eq!(seen[0].payload.call_id, "call-1");
    assert_eq!(seen[0].payload.output, "new\n");
    assert_eq!(seen[0].payload.full_output, "old\nnew\n");
    assert_eq!(seen[0].payload.line_count, 2);
}

#[tokio::test]
async fn progress_without_session_or_message_is_skipped() {
    let runtime = runtime();
    let context = runtime.context();
    let mut missing_session = addressed_request();
    missing_session.session_id = None;
    assert!(!publish_progress(
        &context,
        &missing_session,
        "call-1",
        &fields()
    ));
    let mut missing_message = addressed_request();
    missing_message.tool_message_id = None;
    assert!(!publish_progress(
        &context,
        &missing_message,
        "call-1",
        &fields()
    ));
}
