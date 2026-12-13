use super::*;

#[test]
fn idle_requires_opt_in_and_valid_grace() {
    for json in [
        r#"{}"#,
        r#"{"host":{"idle_grace_seconds":0}}"#,
        r#"{"host":{"idle_exit_enabled":true,"idle_grace_seconds":86401}}"#,
    ] {
        assert_eq!(
            serde_json::from_str::<Config>(json).unwrap().host.grace(),
            None
        );
    }
    let config: Config = serde_json::from_str(r#"{"host":{"idle_exit_enabled":true}}"#).unwrap();
    assert_eq!(config.host.grace(), Some(Duration::from_secs(900)));
}

#[test]
fn response_body_holds_admission_and_fast_requests_invalidate_a_sample() {
    let gate = Gate::default();
    assert!(gate.candidate().is_none());
    let response = gate
        .enter()
        .unwrap()
        .hold(Response::new(Body::from("stream")));
    assert!(gate.candidate().is_none());
    assert_eq!(response.body().size_hint().exact(), Some(6));
    drop(response);
    let first = gate.candidate().unwrap();
    drop(gate.enter().unwrap());
    assert!(!gate.close_if_idle(first, || true));
    let second = gate.candidate().unwrap();
    assert!(!gate.close_if_idle(second, || false));
    assert!(gate.close_if_idle(second, || true));
    assert!(gate.enter().is_none());
}

#[test]
fn each_source_prevents_idle_exit() {
    assert!(Counts::default().idle());
    for counts in [
        Counts {
            active_turns: 1,
            ..Default::default()
        },
        Counts {
            queued_turns: 1,
            ..Default::default()
        },
        Counts {
            active_agents: 1,
            ..Default::default()
        },
        Counts {
            waiting_for_action: 1,
            ..Default::default()
        },
        Counts {
            running_members: 1,
            ..Default::default()
        },
        Counts {
            live_jobs: 1,
            ..Default::default()
        },
        Counts {
            pending_writes: 1,
            ..Default::default()
        },
    ] {
        assert!(!counts.idle());
    }
}

#[test]
fn ut_upgrade_cancellation_reopens_writes_and_stale_ticket_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let ticket = dir.path().join("ticket");
    let owner = File::create_new(&ticket).unwrap();
    owner.lock_shared().unwrap();
    let gate = Gate::default();
    let active = gate.enter_http(true).unwrap();
    assert!(live_handoff(Some(&ticket)));
    assert!(!gate.prepare_handoff(true));
    assert!(gate.enter_http(true).is_none());
    assert!(gate.enter_http(false).is_some());
    drop(active);
    assert!(gate.prepare_handoff(true));
    drop(owner);
    assert!(!gate.commit_handoff(|| live_handoff(Some(&ticket))));
    assert!(!gate.prepare_handoff(false));
    assert!(gate.enter_http(true).is_some());
}

/// SDV: Every race must have one outcome. Even an already finished request
/// invalidates the sample that the idle timer took before the barrier.
#[test]
fn idle_commit_and_concurrent_arrivals_have_one_linearization_point() {
    use std::sync::Barrier;
    for clients in [1, 8, 32] {
        let races: Vec<_> = (0..128)
            .map(|_| {
                let gate = Gate::default();
                drop(gate.enter().unwrap());
                let candidate = gate.candidate().unwrap();
                (gate, candidate, Barrier::new(clients + 1))
            })
            .collect();
        std::thread::scope(|scope| {
            let workers = (0..clients)
                .map(|_| {
                    scope.spawn(|| {
                        races
                            .iter()
                            .map(|(gate, _, barrier)| {
                                barrier.wait();
                                gate.enter_http(true).is_some()
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect::<Vec<_>>();
            let closed = races
                .iter()
                .map(|(gate, rev, barrier)| {
                    barrier.wait();
                    gate.close_if_idle(*rev, || true)
                })
                .collect::<Vec<_>>();
            for worker in workers {
                let admitted = worker.join().unwrap();
                for (index, (&accepted, &exited)) in admitted.iter().zip(&closed).enumerate() {
                    assert_ne!(accepted, exited, "clients={clients} round={index}");
                }
            }
        });
    }
}

#[test]
fn cancelled_handoff_does_not_commit_a_late_idle_sample() {
    let gate = Gate::default();
    let writer = gate.enter_http(true).unwrap();
    assert!(!gate.prepare_handoff(true));
    assert!(gate.enter_http(true).is_none());
    let reader = gate.enter_http(false).unwrap();
    drop(writer);
    assert!(gate.prepare_handoff(true));
    assert!(!gate.commit_handoff(|| false));
    assert!(!gate.prepare_handoff(false));
    assert!(!gate.commit_handoff(|| true));
    assert!(gate.enter_http(true).is_some());
    drop(reader);
}
