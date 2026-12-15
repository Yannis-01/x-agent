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

#[test]
fn cancelled_update_reopens_first_write_even_before_the_next_tick() {
    let temp = tempfile::tempdir().unwrap();
    let ticket = temp.path().join("handoff");
    let owner = std::fs::File::create_new(&ticket).unwrap();
    owner.lock_shared().unwrap();
    let gate = Gate::default();
    assert!(gate.prepare_handoff(true));
    assert!(
        gate.enter_request(AdmissionKind::NewWrite, Some(&ticket))
            .is_none()
    );
    drop(owner);
    let admitted = gate
        .enter_request(AdmissionKind::NewWrite, Some(&ticket))
        .expect("withdrawn");
    assert!(!gate.commit_handoff(|| true));
    drop(admitted);
    assert!(gate.prepare_handoff(true));
    assert!(gate.commit_handoff(|| true));
    assert!(
        gate.enter_request(AdmissionKind::NewWrite, Some(&ticket))
            .is_none()
    );
}

#[test]
fn waiting_subagents_draining_members_jobs_and_writes_must_each_release_before_close() {
    use agent_coordination_contracts::team::TeamSummary;
    for population in [1, 64, 2048] {
        let mut teams = (0..population)
            .map(|index| TeamSummary {
                name: format!("team-{index}"),
                member_count: 3,
                running_count: 1,
                idle_count: 1,
            })
            .collect::<Vec<_>>();
        let gate = Gate::default();
        drop(gate.enter_http(true).unwrap());
        let generation = gate.candidate().unwrap();
        let mut counts = Counts {
            active_agents: population,
            waiting_for_action: 1,
            live_jobs: population,
            pending_writes: 1,
            ..Default::default()
        };
        counts.include_teams(&teams).unwrap();
        assert_eq!(counts.running_members, 2 * population as u64);
        assert!(!gate.close_if_idle(generation, || counts.idle()));
        for team in &mut teams {
            team.running_count = 0;
            team.idle_count = 2;
        }
        counts.include_teams(&teams).unwrap();
        assert_eq!(counts.running_members, population as u64);
        counts.active_agents = 0;
        counts.live_jobs = 0;
        counts.pending_writes = 0;
        counts.waiting_for_action = 0;
        assert!(!gate.close_if_idle(generation, || counts.idle()));
        assert!(gate.prepare_handoff(true));
        assert!(!gate.commit_handoff(|| counts.idle()));
        for team in &mut teams {
            team.idle_count = 3;
        }
        counts.include_teams(&teams).unwrap();
        for remaining in [
            Counts {
                waiting_for_action: 1,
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
            assert!(!gate.commit_handoff(|| remaining.idle()));
        }
        assert!(gate.commit_handoff(|| counts.idle()));
        teams[0].idle_count = 4;
        assert!(counts.include_teams(&teams).is_none());
        teams[0].idle_count = 3;
        teams[0].running_count = 1;
        assert!(counts.include_teams(&teams).is_none());
    }
}

#[test]
fn handoff_still_checks_permissions_jobs_and_team_members_when_all_loops_can_pause() {
    let active = || Counts {
        active_agents: 2,
        running_sessions: vec!["s1".into(), "s2".into()],
        ..Default::default()
    };
    assert!(!active().idle());
    assert!(active().handoff_candidate());
    for unsafe_counts in [
        Counts {
            waiting_for_action: 1,
            ..active()
        },
        Counts {
            running_members: 1,
            ..active()
        },
        Counts {
            live_jobs: 1,
            ..active()
        },
        Counts {
            active_turns: 1,
            ..active()
        },
        Counts {
            queued_turns: 1,
            ..active()
        },
        Counts {
            pending_writes: 1,
            ..active()
        },
        Counts {
            active_agents: 3,
            ..active()
        },
    ] {
        assert!(!unsafe_counts.handoff_candidate());
    }
}

#[test]
fn only_the_locked_full_ticket_identifies_a_live_launcher() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ticket");
    let mut request = File::create_new(&path).unwrap();
    request.write_all(&[7; 32]).unwrap();
    assert_eq!(live_ticket(Some(&path)), None);
    request.lock_shared().unwrap();
    assert_eq!(live_ticket(Some(&path)), Some([7; 32]));
    drop(request);
    assert_eq!(live_ticket(Some(&path)), None);
    let truncated = File::options()
        .read(true)
        .write(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    truncated.lock_shared().unwrap();
    assert_eq!(live_ticket(Some(&path)), None);
}

/// An unparked agent is intentionally last in one ordering. Its in-memory state
/// allows handoff consideration, but the durable checkpoint must still veto it.
#[tokio::test]
async fn mixed_activity_blocks_idle_and_update_until_each_last_source_settles() {
    use agent_coordination_contracts::team::TeamSummary;
    use codeagent_plugin_task_jobs::plugin::jobs::{
        JobActivity, TaskJobsPlugin, TaskJobsPluginConfig, TaskJobsService,
    };
    use cordis_plugin_sdk::{PreparedPlugin, Runtime};
    use task_jobs_contracts::{JobKind, JobSpec, OutputMode, TaskJobs, Terminal, Termination};

    #[derive(Clone, Copy, Debug)]
    enum Source {
        Member,
        Subagent,
        Job,
        Write,
    }
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let ctx = runtime.context();
    let dir = tempfile::tempdir().unwrap();
    let jobs = JobActivity::default();
    let config = TaskJobsPluginConfig {
        activity: jobs.clone(),
        enabled: true,
        max_running_per_session: 2,
        output_limit: 1024,
        termination_grace: Duration::ZERO,
        output_root: dir.path().to_owned(),
        events: Arc::new(|_| {}),
    };
    let fiber = ctx
        .spawn(PreparedPlugin::prepare(TaskJobsPlugin, config).unwrap())
        .await
        .unwrap();
    let registry = ctx
        .get::<TaskJobsService>()
        .unwrap()
        .call(|s, _| s.registry().clone())
        .unwrap();
    let mut order = [Source::Member, Source::Subagent, Source::Job, Source::Write];
    for i in 0..8 {
        if i == 4 {
            order.reverse();
        }
        order.rotate_left(1);
        let host = tempfile::tempdir().unwrap();
        let journal = crate::service::execution_recovery::Journal::open(host.path()).unwrap();
        let update = Gate::default();
        let idle = Gate::default();
        drop(idle.enter().unwrap());
        let candidate = idle.candidate().unwrap();
        let writes = DetachedWrites::default();
        let mut write = Some(writes.admit().unwrap());
        let job = registry
            .start(
                JobSpec {
                    kind: JobKind::Managed,
                    label: format!("mixed-{i}"),
                    owner: core_contracts::SessionId::from("parent"),
                    parent_session_id: None,
                    owning_turn: None,
                    tool_call: None,
                    attributes: Default::default(),
                    is_resume: false,
                    foreground: false,
                    task_id: None,
                    termination: Termination::Unsupported,
                    cancel: None,
                    output: OutputMode::Append,
                    output_limit: None,
                    liveness: Default::default(),
                },
                Box::new(|_| Ok(())),
            )
            .unwrap();
        let mut member = TeamSummary {
            name: "team".into(),
            member_count: 1,
            running_count: 1,
            idle_count: 0,
        };
        let mut agent = VisibilityStatus::Busy;
        assert_eq!(jobs.live_count(), Some(1));
        assert!(update.prepare_handoff(true));
        journal.request_handoff(Some(Instant::now() + Duration::from_secs(20)));
        for step in 0..=order.len() {
            let mut sample = Counts {
                pending_writes: writes.in_flight(),
                live_jobs: jobs.live_count().unwrap(),
                ..Default::default()
            };
            sample.include_agent(&agent, &LoopStatus::Running, "unparked-child");
            sample.include_teams(std::slice::from_ref(&member)).unwrap();
            let finished = step == order.len();
            assert_eq!(
                idle.close_if_idle(candidate, || sample.idle()),
                finished,
                "{order:?} step={step}"
            );
            assert_eq!(
                update.commit_handoff(|| sample.handoff_candidate()
                    && journal.commit_handoff(&sample.running_sessions, &[9; 32], || true)),
                finished,
                "{order:?} step={step}"
            );
            let Some(source) = order.get(step) else { break };
            match source {
                Source::Member => member.idle_count = 1,
                Source::Subagent => agent = VisibilityStatus::Idle,
                Source::Write => drop(write.take()),
                Source::Job => {
                    registry.finish(&job, Terminal::Completed, None);
                }
            }
            // The shutdown request can move a member out of Running before
            // its final write or actual exit. It must remain counted.
            member.running_count = 0;
        }
        assert!(update.enter_http(true).is_none());
        assert!(idle.enter_http(true).is_none());
    }
    fiber.dispose().await.unwrap();
}

#[test]
fn drain_settlements_are_counted_writes_and_commit_seals_every_entry() {
    use axum::http::Method;
    let gate = Gate::default();
    assert!(gate.prepare_handoff(true));
    for (method, route) in [
        (Method::POST, "/"),
        (Method::PATCH, "/api/v2/permission/id/reply"),
        (Method::POST, "/api/v2/session/id/prompt_async"),
        (Method::POST, "/api/v2/permission/id/nested/reply"),
        (Method::POST, "/api/v2/permission//reply"),
        (Method::POST, "/api/v2/permission/id/explain"),
        (Method::POST, "/api/v2/question/id/reject/more"),
    ] {
        assert!(
            gate.enter_request(AdmissionKind::mutation(&method, route), None)
                .is_none()
        );
    }
    for path in [
        "/api/v1/permission/id/reply",
        "/api/v2/permission/id/reply",
        "/api/v1/question/id/reply",
        "/api/v2/question/id/reply",
        "/api/v1/question/id/reject",
        "/api/v2/question/id/reject",
        "/api/v2/task/id/cancel",
        "/api/v2/session/id/abort",
    ] {
        let kind = AdmissionKind::mutation(&Method::POST, path);
        let lease = gate.enter_request(kind, None).expect("existing operation");
        assert!(!gate.prepare_handoff(true));
        assert!(!gate.commit_handoff(|| true));
        assert!(gate.enter_http(true).is_none());
        drop(lease);
        assert!(gate.prepare_handoff(true));
    }
    assert!(gate.commit_handoff(|| true));
    assert!(
        gate.enter_request(AdmissionKind::Settlement, None)
            .is_none()
    );
    assert!(gate.enter().is_none());
}
