//! 不依赖导出器，按 SDK 区分活动 Run 与短暂保留的发布上下文。
use super::*;
use agent_observation::{current, current_context, for_run, in_turn, run_root};
use futures_util::poll;

#[tokio::test]
async fn dropping_a_pending_turn_closes_only_its_run_and_restores_the_caller() {
    let session = "obs-dropped-turn";
    let caller = Observation::run(session, "caller", None).unwrap();
    in_turn(Some(caller.context()), async {
        let child = Observation::run(session, "child", None).unwrap();
        let mut task = Box::pin(in_turn(Some(child.context()), async move {
            let _owner = child;
            let turn = Observation::turn(session, "child", "child/1").unwrap();
            in_turn(Some(turn.context()), std::future::pending::<()>()).await;
        }));
        assert!(poll!(&mut task).is_pending());
        assert_eq!(current_context().unwrap().operation_id(), Some("caller"));
        drop(task);
        assert_eq!(current(session).unwrap().operation_id(), Some("caller"));
        assert_eq!(
            for_run(session, "child").unwrap().turn_id(),
            Some("child/1")
        );
    })
    .await;
    drop(caller);
    assert!(current(session).is_none());
    assert!(current_context().is_none());
}

#[tokio::test]
async fn missing_or_foreign_scope_never_creates_or_advances_a_run() {
    let session = "obs-no-parent";
    assert!(Observation::turn(session, "missing", "t").is_none());
    assert!(run_root(session, "missing").is_none());
    let run = Observation::run(session, "actual", None).unwrap();
    in_turn(Some(Context::root("test", "foreign")), async {
        assert!(Observation::turn(session, "actual", "t").is_none());
    })
    .await;
    assert!(current(session).unwrap().turn_id().is_none());
    drop(run);
    assert!(current(session).is_none());
}
