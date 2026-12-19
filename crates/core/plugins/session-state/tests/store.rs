//! 会话 FIFO 与领取互斥的公开服务回归。
use codeagent_plugin_session_state::service;
use core_contracts::{CancellationToken, SessionId};
use session_state_contracts::*;
use std::sync::Arc;

mod support;
use support::{claim, command, prompt};

/// 检查首批边界、运行期命令互斥和取消后的安全退出。
#[test]
fn command_waits_for_idle_and_blocks_followers_until_release() {
    let api = service().api;
    let sid = SessionId::from("sid");
    for req in [prompt("P1"), prompt("P2"), command(), prompt("P3")] {
        api.enqueue(req).unwrap();
    }
    let batch = api.acquire(claim("P1")).unwrap();
    assert_eq!(
        batch.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(),
        ["P1", "P2"]
    );
    assert_eq!(api.get_status(&sid).unwrap().status, SessionStatus::Busy);
    assert_eq!(
        api.consume(&[&batch[1].work_token]),
        Err(StateError::InvalidBatch)
    );
    api.consume(&[&batch[0].work_token, &batch[1].work_token])
        .unwrap();
    for work in batch {
        api.release(work.work_token).unwrap();
    }
    assert_eq!(api.acquire(claim("C")).unwrap_err(), StateError::NotReady);
    api.transition_status(&sid, SessionStatus::Busy, SessionStatus::Idle)
        .unwrap();
    api.abort(&sid).unwrap();
    let cmd = api.acquire(claim("C")).unwrap().pop().unwrap();
    assert!(!cmd.cancellation_token.is_cancelled());
    api.abort(&sid).unwrap();
    assert!(cmd.cancellation_token.is_cancelled());
    assert_eq!(api.acquire(claim("P3")).unwrap_err(), StateError::NotReady);
    api.release(cmd.work_token).unwrap();
    assert_eq!(api.acquire(claim("P3")).unwrap()[0].id, "P3");
}

/// 同一标识在另一个服务代次中重新领取时必须拒绝旧令牌。
#[test]
fn tokens_are_bound_to_the_service_generation() {
    let old = service().api;
    let new = service().api;
    old.enqueue(prompt("P")).unwrap();
    new.enqueue(prompt("P")).unwrap();
    let stale = old.acquire(claim("P")).unwrap().pop().unwrap();
    let current = new.acquire(claim("P")).unwrap().pop().unwrap();
    assert_eq!(
        new.release(stale.work_token).unwrap_err().error,
        StateError::StaleToken
    );
    new.consume(&[&current.work_token]).unwrap();
    let rejected = new.requeue(current.work_token).unwrap_err();
    assert_eq!(rejected.error, StateError::AlreadyConsumed);
    new.release(rejected.token).unwrap();
}

/// 运行期间禁止跳过 NextRun、异主体或配置不兼容的项。
#[test]
fn steer_never_skips_a_barrier() {
    let sid = SessionId::from("sid");
    let mut next = prompt("P2");
    let mut other = prompt("P2");
    let mut changed = prompt("P2");
    if let WorkPayload::Prompt { mode, .. } = &mut next.payload {
        *mode = PromptMode::NextRun;
    }
    other.principal = "device:2".into();
    if let WorkPayload::Prompt { key, .. } = &mut changed.payload {
        *key = "different".into();
    }
    for barrier in [next, other, changed] {
        let api = service().api;
        for req in [prompt("P1"), barrier, prompt("P3")] {
            api.enqueue(req).unwrap();
        }
        let batch = api.acquire(claim("P1")).unwrap();
        assert_eq!(batch.len(), 1);
        api.transition_status(&sid, SessionStatus::Busy, SessionStatus::RequiresAction)
            .unwrap();
        let req = AcquireRequest {
            target: AcquireTarget::Steer {
                head: "P3".into(),
                compatibility_key: "model".into(),
                cancel: CancellationToken::new(),
            },
            ..claim("P3")
        };
        assert!(api.acquire(req).is_err());
        assert_eq!(
            api.transition_status(&sid, SessionStatus::RequiresAction, SessionStatus::Idle),
            Err(StateError::InvalidTransition)
        );
    }
}

/// 隐藏项既不能影响公开版本与排位，也不能被客户撤销。
#[test]
fn public_views_ignore_internal_and_foreign_work() {
    let api = service().api;
    let sid = SessionId::from("sid");
    let public = || with_queue_principal("launcher", || api.list(&sid)).unwrap();
    let before = public();
    let hidden = EnqueueRequest {
        source: WorkSource::Internal,
        display: None,
        ..prompt("I")
    };
    assert_eq!(api.enqueue(hidden).unwrap().position, None);
    assert_eq!(
        api.enqueue(EnqueueRequest {
            principal: "device:2".into(),
            ..prompt("D")
        })
        .unwrap()
        .position,
        Some(1)
    );
    assert_eq!(public(), before);
    assert_eq!(api.enqueue(prompt("P")).unwrap().position, Some(1));
    assert_eq!(public().items.len(), 1);
    assert!(public().items[0].scheduling.is_none());
    for id in ["I", "D"] {
        assert_eq!(
            with_queue_principal("launcher", || api.remove(&sid, &id.into())),
            Err(StateError::NotFound)
        );
    }
}

/// 两次领取同一输入，只有一个线程成功，接管前保持容量占用。
#[test]
fn concurrent_start_and_prompt_capacity() {
    let api = Arc::new(service().api);
    api.enqueue(prompt("P")).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let workers = [0, 1].map(|_| {
        let start = barrier.clone();
        let api = api.clone();
        std::thread::spawn(move || {
            start.wait();
            api.acquire(claim("P"))
        })
    });
    let mut results = workers.map(|worker| worker.join().unwrap());
    results.sort_by_key(|r| r.is_err());
    let [claimed, denied] = results;
    let work = claimed.unwrap().pop().unwrap();
    assert_eq!(denied.unwrap_err(), StateError::NotReady);
    let capacity = agent_runtime_contracts::execution_and_scheduling::RuntimeConfig::default()
        .max_pending_inputs;
    for index in 1..capacity {
        api.enqueue(prompt(&format!("waiting-{index}"))).unwrap();
    }
    assert_eq!(api.enqueue(prompt("P2")), Err(StateError::QueueFull));
    api.consume(&[&work.work_token]).unwrap();
    assert_eq!(api.enqueue(prompt("P2")).unwrap().position, Some(capacity));
}

/// 旧信号和无权限的请求均不能中止新的命令尝试。
#[test]
fn command_retries_have_distinct_cancellation_sources() {
    let api = service().api;
    let sid = SessionId::from("sid");
    assert_eq!(api.enqueue(command()).unwrap().position, None);
    assert_eq!(
        api.enqueue(command()),
        Err(StateError::CommandAlreadyQueued)
    );
    let first = api.acquire(claim("C")).unwrap().pop().unwrap();
    api.requeue(first.work_token).unwrap();
    let second = api.acquire(claim("C")).unwrap().pop().unwrap();
    first.cancellation_token.cancel();
    assert_eq!(
        with_queue_principal("device:2", || api.abort(&sid)),
        Err(StateError::Forbidden)
    );
    assert!(!second.cancellation_token.is_cancelled());
    with_queue_principal("launcher", || api.abort(&sid)).unwrap();
    assert!(second.cancellation_token.is_cancelled());
    api.release(second.work_token).unwrap();
    with_queue_principal("launcher", || api.abort(&sid)).unwrap();
}

/// 不同命令竞争同一个命令位，第二次执行请求不能重复取得资格。
#[test]
fn concurrent_commands_share_one_slot() {
    let api = service().api;
    let start = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let start = &start;
        let api = &api;
        ["C1", "C2"]
            .map(|id| {
                scope.spawn(move || {
                    let req = EnqueueRequest {
                        id: id.into(),
                        ..command()
                    };
                    start.wait();
                    api.enqueue(req)
                })
            })
            .map(|worker| worker.join().unwrap())
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(results.contains(&Err(StateError::CommandAlreadyQueued)));
    let first = api.acquire(claim("C")).unwrap().pop().unwrap();
    assert_eq!(
        first.id,
        results.into_iter().find_map(Result::ok).unwrap().id
    );
    assert_eq!(api.acquire(claim("C")).unwrap_err(), StateError::NotReady);
    api.release(first.work_token).unwrap();
}

/// 满队时撤销和领取只能有一方获胜，终止首项后恰好恢复一个名额。
#[test]
fn removal_and_acquisition_are_mutually_exclusive() {
    let api = service().api;
    let sid = SessionId::from("sid");
    let capacity = agent_runtime_contracts::execution_and_scheduling::RuntimeConfig::default()
        .max_pending_inputs;
    let mut first = prompt("P");
    // 首项单独启动，避免一次领取整批后无法判定究竟恢复了几个名额。
    if let WorkPayload::Prompt { mode, .. } = &mut first.payload {
        *mode = PromptMode::NextRun;
    }
    api.enqueue(first).unwrap();
    for index in 1..capacity {
        api.enqueue(prompt(&format!("waiting-{index}"))).unwrap();
    }
    assert_eq!(api.enqueue(prompt("extra")), Err(StateError::QueueFull));
    let start = std::sync::Barrier::new(2);
    let (claimed, removed) = std::thread::scope(|scope| {
        let claimant = scope.spawn(|| {
            start.wait();
            api.acquire(claim("P"))
        });
        let remover = scope.spawn(|| {
            start.wait();
            with_queue_principal("launcher", || api.remove(&sid, &"P".into()))
        });
        (claimant.join().unwrap(), remover.join().unwrap())
    });
    match (claimed, removed) {
        (Ok(mut batch), Err(StateError::NotReady)) => {
            assert_eq!(batch.len(), 1);
            assert_eq!(api.enqueue(prompt("extra")), Err(StateError::QueueFull));
            api.release(batch.pop().unwrap().work_token).unwrap()
        }
        (Err(StateError::NotReady), Ok(work)) => assert_eq!(work.id, "P"),
        other => panic!("领取与撤销必须只有一方成功 {other:?}"),
    }
    assert_eq!(
        api.enqueue(prompt("extra")).unwrap().position,
        Some(capacity)
    );
    assert_eq!(api.enqueue(prompt("overflow")), Err(StateError::QueueFull));
    assert!(
        api.list(&sid)
            .unwrap()
            .items
            .iter()
            .all(|item| item.id != "P")
    );
}
