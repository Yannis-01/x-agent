use super::*;
use core_contracts::sse_event::EventAppendInput;
use cordis_rs::{InjectSpec, Listener, ListenerOptions};
use std::future::Future;

/// 在 `PublicEventRequested` 上安装观察者，按到达顺序记录载荷里的 `index` 并回执。
///
/// 回执一律报告失败：测试只关心到达顺序，不连接真实的日志。
async fn arrivals(
    runtime: &cordis_rs::Runtime,
    namespace: cordis_rs::EventNamespace,
    scope: &cordis_rs::EventScope,
) -> Arc<Mutex<Vec<u64>>> {
    let arrivals = Arc::new(Mutex::new(Vec::new()));
    let recorded = arrivals.clone();
    let scope = scope.clone();
    runtime
        .context()
        .inject("test.publish-order", InjectSpec::none(), move |context| {
            let recorded = recorded.clone();
            let namespace = namespace.clone();
            let scope = scope.clone();
            async move {
                context
                    .with_event_namespace(namespace)
                    .map_err(std::io::Error::other)?
                    .with_event_scope(scope)
                    .map_err(std::io::Error::other)?
                    .on(
                        Listener::<PublicEventRequested>::observer_sync(move |_, request| {
                            recorded
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .push(request.input.payload["index"].as_u64().unwrap_or_default());
                            request.acknowledge(Err(EventAppendError::Unavailable));
                            Ok(())
                        })
                        .options(ListenerOptions::scoped()),
                    )
                    .map_err(std::io::Error::other)?;
                Ok::<(), std::io::Error>(())
            }
        })
        .await
        .unwrap()
        .ready()
        .await
        .unwrap();
    arrivals
}

fn publish(binding: EventScopeBinding, index: u64) -> impl Future<Output = ()> {
    async move {
        let _ = binding
            .publish_input(
                format!("ordered:{index}"),
                index as i64,
                EventAppendInput::new(
                    "message.part.delta",
                    binding.origin().session.clone(),
                    serde_json::json!({ "index": index }),
                ),
            )
            .await;
    }
}

/// 同一来源上连续调用 `publish` 时，请求到达总线的顺序必须与调用顺序一致。
///
/// 每次发布各自进入阻塞线程池时，后发出的请求可能先被调度并先到达总线。
/// 总线按到达顺序分配日志序号，早发的事件会排到后面，并且这个顺序无法在读取侧纠正。
#[tokio::test]
async fn consecutive_publishes_reach_the_bus_in_call_order() {
    let runtime = cordis_rs::Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context().clone();
    let namespace = context.new_event_namespace();
    // 与作用域目录的建法一致：绑定建立在自己的命名空间里，并使用根上下文的子作用域。
    let scoped = context
        .with_event_namespace(namespace)
        .map_err(std::io::Error::other)
        .unwrap()
        .with_child_event_scope();
    let parent = EventScopeBinding::new(
        scoped,
        namespace,
        EventOrigin {
            session: Some("session".into()),
            ..Default::default()
        },
    );
    // 监听器登记在父作用域上，才能收到子作用域发出的请求。
    let arrivals = arrivals(&runtime, namespace, parent.scope()).await;
    let binding = parent.turn("turn".into(), "execution".into());

    let total = 32;
    let published: Vec<_> = (0..total)
        .map(|index| publish(binding.clone(), index))
        .collect();
    futures_util::future::join_all(published).await;

    assert_eq!(
        *arrivals.lock().unwrap_or_else(|error| error.into_inner()),
        (0..total).collect::<Vec<_>>()
    );
}

#[test]
fn normalize_workspace_treats_verbatim_and_plain_paths_as_the_same_key() {
    let plain = normalize_workspace("E:\\project\\agent\\workspace").unwrap();
    assert_eq!(
        normalize_workspace(r"\\?\E:\project\agent\workspace").unwrap(),
        plain
    );
    assert_eq!(
        normalize_workspace(r"\\?\UNC\server\share\workspace").unwrap(),
        "//server/share/workspace"
    );
    assert!(normalize_workspace("relative/workspace").is_err());
}

#[test]
fn normalize_workspace_handles_multibyte_utf8_paths() {
    #[cfg(windows)]
    {
        // "D:/飞书" 共 9 字节，索引 8 落在 '书'（6..9）内部；"\\?\D:\飞" 替换斜杠后索引 8 落在 '飞'（7..10）内部。
        let plain = normalize_workspace("D:\\飞书").unwrap();
        assert_eq!(plain, "d:/飞书");
        assert_eq!(normalize_workspace(r"\\?\D:\飞书").unwrap(), plain);

        let single_plain = normalize_workspace("D:\\飞").unwrap();
        assert_eq!(single_plain, "d:/飞");
        assert_eq!(normalize_workspace(r"\\?\D:\飞").unwrap(), single_plain);

        let unc_plain = normalize_workspace(r"\\server\飞书\工作区").unwrap();
        assert_eq!(unc_plain, "//server/飞书/工作区");
        assert_eq!(
            normalize_workspace(r"\\?\UNC\server\飞书\工作区").unwrap(),
            unc_plain
        );
        assert_eq!(
            normalize_workspace(r"\\?\unc\server\飞书\工作区").unwrap(),
            unc_plain
        );
    }
    #[cfg(not(windows))]
    {
        // "/Users/" 共 7 字节，索引 8 落在 '中'（7..10）内部。
        assert_eq!(
            normalize_workspace("/Users/中/飞书").unwrap(),
            "/Users/中/飞书"
        );
    }
    assert!(normalize_workspace("飞书/工作区").is_err());
}
