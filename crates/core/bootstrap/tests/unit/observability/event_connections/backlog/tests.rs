use super::*;

#[test]
fn delivery_uses_one_committed_head_per_session_and_tracks_transport_progress() {
    let backlog = EventBacklog::default();
    let sse = backlog.track(Transport::Sse, "session-one", 4).unwrap();
    let socket = backlog
        .track(Transport::NativeWebSocket, "session-one", 7)
        .unwrap();
    let other = backlog
        .track(Transport::BrowserWebSocket, "session-two", 0)
        .unwrap();
    sse.advance(9);
    sse.advance(5);
    socket.advance(8);

    let mut batches = 0;
    let observed = backlog
        .observe(|sessions| {
            batches += 1;
            assert_eq!(
                sessions,
                [
                    Arc::<str>::from("session-one"),
                    Arc::<str>::from("session-two")
                ]
            );
            Ok(vec![Some(13), None])
        })
        .unwrap();
    assert_eq!(batches, 1);
    assert_eq!(observed.sse.active_connections, 1);
    assert_eq!(observed.sse.sampled_connections, 1);
    assert_eq!(observed.sse.pending_durable_events, 4);
    assert_eq!(observed.sse.max_pending_durable_events, 4);
    assert_eq!(observed.native_websocket.pending_durable_events, 5);
    assert_eq!(observed.browser_websocket.active_connections, 1);
    // 没有持久事件头的会话待办为 0，仍参与采样。
    assert_eq!(observed.browser_websocket.sampled_connections, 1);
    assert_eq!(observed.browser_websocket.pending_durable_events, 0);
    assert!(
        !serde_json::to_string(&observed)
            .unwrap()
            .contains("session-one")
    );

    drop((sse, socket, other));
    let observed = backlog
        .observe(|_| panic!("关闭的连接不能触发查询"))
        .unwrap();
    assert_eq!(observed.sse.active_connections, 0);
    assert_eq!(observed.native_websocket.active_connections, 0);
    assert_eq!(observed.browser_websocket.active_connections, 0);
}

#[test]
fn head_collection_is_bounded_and_counts_each_sampled_connection() {
    let backlog = EventBacklog::default();
    let connections = (0..=MAX_EVENT_HEAD_BATCH)
        .map(|index| {
            backlog
                .track(Transport::Sse, &format!("scope-{index}"), 0)
                .unwrap()
        })
        .collect::<Vec<_>>();
    let second = backlog.track(Transport::Sse, "scope-0", 1).unwrap();
    let mut queries = 0;
    let observed = backlog
        .observe(|sessions| {
            queries += 1;
            assert_eq!(sessions.len(), MAX_EVENT_HEAD_BATCH);
            Ok(vec![Some(3); sessions.len()])
        })
        .unwrap()
        .sse;
    assert_eq!(queries, 1);
    assert_eq!(observed.active_connections as usize, connections.len() + 1);
    assert_eq!(
        observed.sampled_connections as usize,
        MAX_EVENT_HEAD_BATCH + 1
    );
    assert_eq!(
        observed.pending_durable_events,
        3 * MAX_EVENT_HEAD_BATCH as u64 + 2
    );
    assert_eq!(observed.max_pending_durable_events, 3);
    drop(second);
}

#[test]
fn connection_closed_while_reading_head_is_not_counted() {
    let backlog = EventBacklog::default();
    let mut closed = backlog.track(Transport::Sse, "scope", 0);
    let observation = backlog
        .observe(|_| {
            drop(closed.take());
            Ok(vec![Some(5)])
        })
        .unwrap();
    assert_eq!(observation.sse.active_connections, 0);
    assert_eq!(observation.sse.sampled_connections, 0);
    assert_eq!(observation.sse.pending_durable_events, 0);
}

#[test]
fn successful_websocket_rewind_counts_pending_replay_on_the_same_connection() {
    let backlog = EventBacklog::default();
    let connection = super::super::connect(Transport::NativeWebSocket, Some(&backlog), "scope", 10);
    let snapshot = || {
        backlog
            .observe(|_| Ok(vec![Some(10)]))
            .unwrap()
            .native_websocket
    };
    assert_eq!(snapshot().pending_durable_events, 0);

    connection.subscription_rebased(4);
    assert_eq!(snapshot().active_connections, 1);
    assert_eq!(snapshot().pending_durable_events, 6);
    connection.durable_sent(5);
    connection.durable_sent(4);
    assert_eq!(snapshot().pending_durable_events, 5);
    drop(connection);
    assert_eq!(snapshot().active_connections, 0);
}
