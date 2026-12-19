//! 队列事件与真实操作交错时，检查可见性、顺序和去重。
use super::*;

/// 空闲首项只唤醒调度器，领取和写入都不改变公开等待区。
#[test]
fn idle_prompt_stays_out_of_the_public_queue() {
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    let public = || with_queue_principal("launcher", || state.list(&sid)).unwrap();
    let empty = public();
    let receipt = state.enqueue(prompt("P")).unwrap();
    assert_eq!(receipt.position, None);
    assert_eq!(public(), empty);
    assert_eq!(state.list(&sid).unwrap().items[0].id, "P");
    let work = state.acquire(claim("P")).unwrap().pop().unwrap();
    assert_eq!(public(), empty);
    state.consume(&[&work.work_token]).unwrap();
    state.release(work.work_token).unwrap();
    assert_eq!(public(), empty);
    assert!(matches!(&events.lock().unwrap()[..],
        [Notice::Ready(r), Notice::Status(s)]
        if r.head == "P" && s.current == SessionStatus::Busy
    ));
}

/// 用静默前驱让首项真实等待，再移除前驱，保留原有的队列排位。
fn enqueue_waiting_prompt(state: &Store, id: &str) {
    let blocker = EnqueueRequest {
        source: WorkSource::Internal,
        display: None,
        ..prompt("blocker")
    };
    let sid = blocker.session_id.clone();
    state.enqueue(blocker).unwrap();
    assert_eq!(state.enqueue(prompt(id)).unwrap().position, Some(1));
    state.remove(&sid, &"blocker".into()).unwrap();
}

/// 在消费通知尚未发送完时撤销后继，旧快照必须先于撤销后的空快照。
#[test]
fn removal_during_consumed_delivery_preserves_commit_order() {
    let sid = SessionId::from("sid");
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    let limit = std::time::Duration::from_secs(5);
    let (arrived, delivery) = std::sync::mpsc::channel();
    let (resume, proceed) = std::sync::mpsc::channel();
    let proceed = Mutex::new(proceed);
    let state = Store::new(None, move |event| {
        if matches!(event, Notice::Consumed(_)) {
            arrived.send(()).unwrap();
            proceed
                .lock()
                .unwrap()
                .recv_timeout(limit)
                .expect("撤销未能在投递期间完成");
        }
        captured.lock().unwrap().push(event);
    })
    .unwrap();
    enqueue_waiting_prompt(&state, "P1");
    let work = state.acquire(claim("P1")).unwrap().pop().unwrap();
    state.enqueue(prompt("P2")).unwrap();
    events.lock().unwrap().clear();
    std::thread::scope(|scope| {
        let commit = scope.spawn(|| state.consume(&[&work.work_token]));
        delivery.recv_timeout(limit).expect("未收到消费通知");
        let removed = with_queue_principal("launcher", || state.remove(&sid, &"P2".into()));
        resume.send(()).unwrap();
        commit.join().unwrap().unwrap();
        assert_eq!(removed.unwrap().id, "P2");
    });
    assert!(matches!(&events.lock().unwrap()[..],
        [Notice::Consumed(c), Notice::Snapshot(first), Notice::Snapshot(last)]
        if c.items.len() == 1 && c.items[0].submission_id == "P1"
        && first.queue.len() == 1 && first.queue[0].submission_id == "P2"
        && last.queue.is_empty()
    ));
}

/// 写入成功的前缀只确认一次，退回的后缀保持原时间和排位，先于命令重试。
#[test]
fn partially_consumed_batch_restores_the_suffix_before_compact() {
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    enqueue_waiting_prompt(&state, "P1");
    for req in [prompt("P2"), command(), prompt("P3")] {
        state.enqueue(req).unwrap();
    }
    let pending = state.list(&sid).unwrap().items;
    let mut batch = state.acquire(claim("P1")).unwrap();
    let second = batch.pop().unwrap();
    let first = batch.pop().unwrap();
    events.lock().unwrap().clear();
    state.consume(&[&first.work_token]).unwrap();
    state.release(first.work_token).unwrap();
    state.requeue(second.work_token).unwrap();
    assert_eq!(state.list(&sid).unwrap().items, pending[1..]);
    state
        .transition_status(&sid, SessionStatus::Busy, SessionStatus::Idle)
        .unwrap();
    assert_eq!(state.acquire(claim("C")).unwrap_err(), StateError::NotReady);
    let retry = state.acquire(claim("P2")).unwrap();
    assert_eq!(retry.len(), 1);
    state.consume(&[&retry[0].work_token]).unwrap();
    let events = events.lock().unwrap();
    let public = events
        .iter()
        .filter(|e| matches!(e, Notice::Consumed(_) | Notice::Snapshot(_)))
        .collect::<Vec<_>>();
    assert!(matches!(&public[..],
        [Notice::Consumed(a), Notice::Snapshot(before), Notice::Consumed(b), Notice::Snapshot(after)]
        if a.items.len() == 1 && a.items[0].submission_id == "P1"
        && before.queue.iter().map(|i| i.submission_id.as_str()).collect::<Vec<_>>() == ["P2", "C", "P3"]
        && b.items == before.queue[..1] && after.queue == before.queue[1..]
    ));
}

/// 内部输入原位退回再接管，调度始终可见，但客户端版本、快照和消费均不变。
#[test]
fn internal_retry_is_invisible_to_clients() {
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    let public = || with_queue_principal("launcher", || state.list(&sid)).unwrap();
    let original = public();
    let internal = EnqueueRequest {
        source: WorkSource::Internal,
        display: None,
        ..prompt("I")
    };
    state.enqueue(internal.clone()).unwrap();
    assert_eq!(state.enqueue(internal), Err(StateError::InvalidInput));
    assert!(matches!(&events.lock().unwrap()[..], [Notice::Ready(r)] if r.head == "I"));
    let pending = state.list(&sid).unwrap().items;
    let work = state.acquire(claim("I")).unwrap().pop().unwrap();
    state.requeue(work.work_token).unwrap();
    assert_eq!(state.list(&sid).unwrap().items, pending);
    assert_eq!(public(), original);
    state
        .transition_status(&sid, SessionStatus::Busy, SessionStatus::Idle)
        .unwrap();
    let retry = state.acquire(claim("I")).unwrap().pop().unwrap();
    state.consume(&[&retry.work_token]).unwrap();
    state.release(retry.work_token).unwrap();
    assert_eq!(public(), original);
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .all(|e| matches!(e, Notice::Ready(_) | Notice::Status(_)))
    );
}

/// 命令退回只能通过查询恢复，撤销后迟到的执行请求不能抢占后继。
#[test]
fn requeued_command_does_not_wake_the_client_twice() {
    let (state, events) = observed();
    let sid = SessionId::from("sid");
    state.enqueue(command()).unwrap();
    state.enqueue(prompt("P")).unwrap();
    let cmd = state.acquire(claim("C")).unwrap().pop().unwrap();
    events.lock().unwrap().clear();
    state.requeue(cmd.work_token).unwrap();
    let public = || with_queue_principal("launcher", || state.list(&sid)).unwrap();
    assert_eq!(public().ready_command.as_deref(), Some("C"));
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .all(|e| matches!(e, Notice::Ready(r) if r.head == "C"))
    );
    events.lock().unwrap().clear();
    let removed = with_queue_principal("launcher", || state.remove(&sid, &"C".into())).unwrap();
    assert_eq!(removed.id, "C");
    assert_eq!(public().ready_command, None);
    assert_eq!(state.acquire(claim("C")).unwrap_err(), StateError::NotReady);
    assert!(matches!(&events.lock().unwrap()[..], [Notice::Ready(r)] if r.head == "P"));
}
