use agent_telemetry::{Level, event, subscribe};
use std::sync::mpsc::channel;

#[test]
fn lazy_without_a_receiver_and_never_broadcasts_between_hosts() {
    let evaluated = std::cell::Cell::new(0);
    let emit = || {
        event!(
            Info,
            "typed_event",
            run_id = {
                evaluated.set(evaluated.get() + 1);
                "run"
            }
        );
    };
    emit();
    assert_eq!(evaluated.get(), 0);
    let (tx, rx) = channel();
    let first = subscribe(move |record| tx.send(record).unwrap());
    emit();
    let entry = rx.try_recv().unwrap();
    assert_eq!(entry.level, Level::Info);
    assert_eq!(entry.keys.run_id.as_deref(), Some("run"));
    assert_eq!(entry.description, "typed_event");
    let second = subscribe(|_| panic!("ambiguous event receiver"));
    emit();
    assert_eq!(evaluated.get(), 1);
    assert!(rx.try_recv().is_err());
    drop(first);
    drop(second);
    emit();
    assert_eq!(evaluated.get(), 1);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    runtime.block_on(async {
        use agent_telemetry::Scope;
        let (tx, rx) = channel();
        let _guard = subscribe(move |e| tx.send(e.keys).unwrap());
        Scope::run("a", "r")
            .turn("t")
            .during(async {
                let task = |id: &'static str| {
                    Scope::current().tool(id).during(async move {
                        tokio::task::yield_now().await;
                        tokio::spawn(Scope::current().during(async move {
                            event!(Warn, "worker_event");
                        }))
                        .await
                        .unwrap();
                    })
                };
                tokio::join!(task("first"), task("second"));
                event!(Info, "different_session", session_id = "other");
            })
            .await;
        let mut calls = Vec::new();
        for _ in 0..2 {
            let keys = rx.try_recv().unwrap();
            assert_eq!(keys.run_id.as_deref(), Some("r"));
            assert_eq!(keys.turn_id.as_deref(), Some("t"));
            calls.push(keys.call_id.unwrap());
        }
        calls.sort();
        assert_eq!(calls, ["first", "second"]);
        let other = rx.try_recv().unwrap();
        assert!(other.run_id.is_none() && other.turn_id.is_none() && other.call_id.is_none());
        let old = Scope::run("old", "session");
        drop(_guard);
        let (new_tx, new_rx) = channel();
        let _new_guard = subscribe(move |e| new_tx.send(e.keys).unwrap());
        old.during(async {
            event!(Info, "retired_task");
        })
        .await;
        assert!(new_rx.try_recv().is_err());
        event!(Debug, "outside_run");
        assert!(new_rx.try_recv().unwrap().session_id.is_none());
    });
}
