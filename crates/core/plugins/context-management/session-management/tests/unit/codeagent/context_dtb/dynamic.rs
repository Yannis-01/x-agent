//! 用显式毫秒时间回放结构化工具结果，不等待实际的波次时间窗。
use super::*;
use context_management_contracts::context::context_dtb::CheckpointPhase;
use serde_json::{Value, json};

fn enabled() -> DynamicTurnConfig {
    DynamicTurnConfig {
        enabled: true,
        ..Default::default()
    }
}

fn create(id: u32) -> Value {
    json!({"task": {"id": id.to_string(), "subject": "stage"}})
}

fn complete(id: u32) -> Value {
    json!({"success":true,"taskId":id.to_string(),"statusChange":{"from":"pending","to":"completed"}})
}

fn total(dtb: &ContextDtb, session: &SessionId, run: &str) -> Option<u32> {
    dtb.tracker
        .update_run(session.as_str(), run, |_, window, _| {
            Some(dtb.config.initial_budget + window.reserve.unwrap_or(dtb.config.additional_budget))
        })
}

struct Replay {
    dtb: ContextDtb,
    session: SessionId,
    done: u32,
    stages: u32,
    used: u32,
    budget: u32,
    phase: Option<u32>,
}

impl Replay {
    fn new(stages: u32) -> Self {
        let dtb = ContextDtb::with_default_ports(enabled());
        let session = SessionId::from("main");
        dtb.start_run(&session, "r", false);
        Self {
            dtb,
            session,
            done: 0,
            stages,
            used: 0,
            budget: 125,
            phase: None,
        }
    }

    fn step(&mut self, finishes: u32) -> Option<String> {
        self.used += 1;
        let mut results = Vec::new();
        if self.used == 1 {
            results.extend((1..=self.stages).map(|id| ("TaskCreate", create(id))));
        }
        for _ in 0..finishes {
            self.done += 1;
            results.push(("TaskUpdate", complete(self.done)));
        }
        let mut names: Vec<_> = results.iter().map(|(name, _)| (*name).to_owned()).collect();
        if names.is_empty() {
            names.push("Read".to_owned());
        }
        let message = self.dtb.on_run_turn_at(
            &self.session,
            "r",
            &names,
            results.iter().map(|(name, v)| (*name, v)),
            u64::from(self.used) * 3000,
        );
        self.budget = total(&self.dtb, &self.session, "r").unwrap();
        self.phase = message.as_ref().map(|_| {
            self.dtb
                .tracker_snapshot("main")
                .unwrap()
                .last_reminder_phase
        });
        message
    }

    fn advance(&mut self, until: u32, finishes: u32) -> Option<String> {
        assert!(until > self.used);
        while self.used + 1 < until {
            self.step(0);
        }
        self.step(finishes)
    }
}

#[test]
fn no_plan_or_short_plan_matches_original_policy_at_every_turn() {
    for stages in [0, 5] {
        let mut replay = Replay::new(stages);
        let mut original = ConversationTurnState::default();
        for t in 1..=165 {
            let phase = record_response_turn(&mut original, &enabled());
            let actual = replay.step(u32::from(stages > 0 && t <= 40 && t % 8 == 0));
            assert_eq!(replay.budget, 125);
            assert_eq!(
                actual,
                phase.map(|p| format_checkpoint_guidance(p, &original, &enabled()))
            );
        }
    }
}

#[test]
fn long_task_shifts_the_entire_reserve_schedule_and_never_extends_on_elapsed_time_alone() {
    let mut replay = Replay::new(10);
    replay.advance(60, 3);
    let mut checkpoints = Vec::new();
    for turn in 61..=235 {
        let msg = replay.step(0);
        assert_eq!(replay.budget, 200);
        if let Some(text) = msg {
            assert!(text.contains("200"), "{turn} {text}");
            if turn == 112 {
                assert!(text.contains("88 of 200"));
            }
            checkpoints.push(turn);
        }
    }
    assert_eq!(checkpoints, [112, 165, 195, 199, 200, 235]);
}

#[test]
fn updates_before_evaluating_the_old_checkpoint_and_corrects_overestimates() {
    let mut replay = Replay::new(10);
    replay.advance(20, 1);
    let text = replay.advance(25, 0).unwrap();
    assert!(text.contains("25 of 200") && text.contains("175 turns remain"));
    for (turn, budget) in [(32, 160), (36, 125), (80, 200), (125, 250)] {
        replay.advance(turn, 1);
        assert_eq!(replay.budget, budget);
    }
    let mut edge = Replay::new(8);
    edge.advance(60, 4);
    assert_eq!(edge.budget, 125);
    assert!(edge.advance(125, 1).is_none());
    assert_eq!(edge.budget, 200);
    assert!(edge.advance(200, 0).unwrap().contains("exhausted"));
}

#[test]
fn a_merged_wave_can_still_complete_a_stage_exactly_once() {
    let mut replay = Replay::new(10);
    replay.advance(20, 0);
    let update = complete(1);
    for ms in [60_001, 60_002, 63_000] {
        assert!(
            replay
                .dtb
                .on_run_turn_at(
                    &replay.session,
                    "r",
                    &["TaskUpdate".into()],
                    std::iter::once(("TaskUpdate", &update)),
                    ms
                )
                .is_none()
        );
        assert_eq!(total(&replay.dtb, &replay.session, "r"), Some(200));
    }
    assert_eq!(replay.dtb.tracker_snapshot("main").unwrap().tool_turns, 21);
}

#[test]
fn merged_completion_reports_exhaustion_once_without_counting_again() {
    let mut replay = Replay::new(2);
    replay.advance(100, 1);
    assert_eq!(replay.budget, 200);
    assert!(replay.advance(130, 0).is_none());
    let finish = complete(2);
    let merged = |now| {
        replay.dtb.on_run_turn_at(
            &replay.session,
            "r",
            &["TaskUpdate".into()],
            std::iter::once(("TaskUpdate", &finish)),
            now,
        )
    };
    let message = merged(390_001).expect("同波次预算降到已用轮数");
    assert!(
        message.contains("exhausted")
            && message.contains("130 tool-call turns against a budget of 130")
    );
    assert!(merged(390_002).is_none());
    let state = replay.dtb.tracker_snapshot("main").unwrap();
    assert_eq!(state.tool_turns, 130);
    assert_eq!(state.last_reminder_phase, CheckpointPhase::Exhausted.code());
    assert!(replay.step(0).is_none());
}

#[test]
fn merged_budget_changes_do_not_repeat_a_wave_reminder() {
    let mut replay = Replay::new(126);
    assert!(replay.advance(125, 0).unwrap().contains("exhausted"));
    // 同一波次内完成 125 项再完成最后一项。预算 125 → 126 → 125。
    let updates: Vec<_> = (1..=126).map(complete).collect();
    for (batch, now, budget) in [
        (&updates[..125], 375_001, 126),
        (&updates[125..], 375_002, 125),
    ] {
        let message = replay.dtb.on_run_turn_at(
            &replay.session,
            "r",
            &vec!["TaskUpdate".into(); batch.len()],
            batch.iter().map(|value| ("TaskUpdate", value)),
            now,
        );
        assert!(message.is_none());
        assert_eq!(total(&replay.dtb, &replay.session, "r"), Some(budget));
    }
    let state = replay.dtb.tracker_snapshot("main").unwrap();
    assert_eq!(state.tool_turns, 125);
    assert_eq!(state.last_reminder_phase, CheckpointPhase::Exhausted.code());
}

#[test]
fn concurrent_agents_reusing_task_ids_have_independent_windows() {
    let dtb = ContextDtb::with_default_ports(enabled());
    let main = SessionId::from("main");
    std::thread::scope(|scope| {
        for (key, n, child) in [
            ("main", 10, false),
            ("worker-a", 15, true),
            ("worker-b", 7, true),
        ] {
            let dtb = &dtb;
            scope.spawn(move || {
                let session = SessionId::from(key);
                dtb.start_run(&session, "r", child);
                let tasks: Vec<_> = (1..=n).map(create).collect();
                let calls = vec![String::from("TaskCreate"); n as usize];
                dtb.on_run_turn_at(
                    &session,
                    "r",
                    &calls,
                    tasks.iter().map(|v| ("TaskCreate", v)),
                    0,
                );
                for turn in 2..=19 {
                    let text = dtb.on_run_turn_at(
                        &session,
                        "r",
                        &["Read".into()],
                        std::iter::empty(),
                        turn * 3000,
                    );
                    assert_eq!(text.is_some(), turn == 13 && !child);
                }
                dtb.on_run_turn_at(
                    &session,
                    "r",
                    &["TaskUpdate".into()],
                    std::iter::once(("TaskUpdate", &complete(1))),
                    60_000,
                );
            });
        }
    });
    assert_eq!(total(&dtb, &main, "r"), Some(200));
    assert_eq!(total(&dtb, &SessionId::from("worker-a"), "r"), Some(300));
    assert_eq!(total(&dtb, &SessionId::from("worker-b"), "r"), Some(140));
    // 迟到的会话创建事件不能清空已经由 BeforeLoopStart 开启的子代理窗口。
    let child = SessionId::from("worker-a");
    dtb.on_session_created(&child, Some("agent-a"));
    assert_eq!(total(&dtb, &child, "r"), Some(300));
    assert_eq!(dtb.tracker_snapshot("worker-a").unwrap().tool_turns, 20);
    assert_eq!(dtb.config(), &enabled());
}

#[test]
fn next_run_replaces_the_window_and_rejects_late_events() {
    let mut replay = Replay::new(10);
    replay.advance(20, 1);
    assert_eq!(replay.budget, 200);
    let dtb = replay.dtb;
    let main = replay.session;
    dtb.start_run(&main, "next", false);
    assert_eq!(total(&dtb, &main, "r"), None);
    dtb.on_run_turn_at(&main, "r", &["Read".into()], std::iter::empty(), 60_001);
    dtb.end_run(&main, "r");
    assert_eq!(dtb.tracker_snapshot("main").unwrap().tool_turns, 0);
    dtb.on_run_turn_at(&main, "next", &["Read".into()], std::iter::empty(), 60_002);
    assert_eq!(dtb.tracker_snapshot("main").unwrap().tool_turns, 1);
    assert_eq!(total(&dtb, &main, "next"), Some(125));
    dtb.end_run(&main, "next");
    dtb.on_run_turn_at(&main, "next", &["Read".into()], std::iter::empty(), 90_000);
    assert_eq!(total(&dtb, &main, "next"), None);
    dtb.start_run(&main, "last", false);
    dtb.on_session_restored(&main);
    assert_eq!(total(&dtb, &main, "last"), None);
    assert_eq!(dtb.tracker_snapshot("main"), None);
}

#[test]
fn repeated_todo_lists_apply_only_once_and_ignore_previous_run_data() {
    let config = DynamicTurnConfig {
        enabled: true,
        initial_budget: 2,
        additional_budget: 2,
    };
    let dtb = ContextDtb::with_default_ports(config);
    let session = SessionId::from("todo");
    let list = json!([{"content":"A","status":"pending"},{"content":"B","status":"in_progress"},{"content":"C","status":"pending"}]);
    let mut changed = list.clone();
    changed[0]["status"] = json!("completed");
    let write = |run: &str, value: Value, time| {
        dtb.on_run_turn_at(
            &session,
            run,
            &["TodoWrite".into()],
            std::iter::once(("TodoWrite", &value)),
            time,
        )
    };
    dtb.start_run(&session, "a", false);
    write("a", json!({"oldTodos":[],"newTodos":list}), 0);
    let update = json!({"oldTodos":list,"newTodos":changed});
    let text = write("a", update.clone(), 3000).unwrap();
    assert!(text.contains("2 of 6") && text.contains("4 turns remain"));
    write("a", update.clone(), 6000);
    assert_eq!(total(&dtb, &session, "a"), Some(6));
    dtb.end_run(&session, "a");
    dtb.start_run(&session, "b", false);
    write("b", update, 9000);
    assert_eq!(total(&dtb, &session, "b"), Some(4));
    dtb.forget_session(&session);
    assert_eq!(total(&dtb, &session, "b"), None);
}

#[test]
fn disabled_plugin_never_collects_a_plan() {
    let dtb = ContextDtb::with_default_ports(DynamicTurnConfig::default());
    let session = SessionId::from("disabled");
    assert!(dtb.start_run(&session, "r", false).is_none());
    assert!(
        dtb.on_run_turn_at(
            &session,
            "r",
            &["TaskCreate".into()],
            std::iter::once(("TaskCreate", &create(1))),
            3000
        )
        .is_none()
    );
    assert!(dtb.tracker_snapshot("disabled").is_none());
}

// 用 paired_replay_1000 -- --ignored --nocapture 单独导出各条轨迹的配对指标。
#[test]
#[ignore = "显式运行 1,000 条轨迹的对照实验并导出 CSV"]
fn paired_replay_1000() {
    let mut seed = 20261215_u64;
    let mut sample = |limit| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        ((seed >> 32) as u32) % limit
    };
    println!(
        "dtb_csv,id,stages,length,base_exhausted,adaptive_exhausted,base_strong,adaptive_strong,base_count,adaptive_count,changes,peak,last_forecast,identical,durations"
    );
    let mut avoided = 0;
    for id in 1..=1000 {
        let n = 3 + sample(12);
        let pace = 3 + sample(26);
        let durations: Vec<_> = (0..n)
            .map(|_| (pace * (50 + sample(101)) / 100).max(1))
            .collect();
        let mut original = ConversationTurnState::default();
        let mut replay = Replay::new(n);
        let (mut exhausted, mut strong, mut count) = ([0; 2], [0; 2], [0; 2]);
        let (mut changes, mut peak, mut last_forecast, mut identical) = (0, 125, 125, true);
        for &duration in &durations {
            for step in 1..=duration {
                // 取最后一步之前的预算，避免用任务完成本身校准预测误差。
                last_forecast = replay.budget;
                let base = record_response_turn(&mut original, &enabled());
                let text = replay.step(u32::from(step == duration));
                let same =
                    text == base.map(|p| format_checkpoint_guidance(p, &original, &enabled()));
                identical &= same;
                if last_forecast != replay.budget {
                    changes += 1;
                }
                peak = peak.max(replay.budget);
                if peak == 125 {
                    assert!(same, "case {id}, turn {}", replay.used);
                }
                for (i, phase) in [base.map(|p| p.code()), replay.phase]
                    .into_iter()
                    .enumerate()
                {
                    if let Some(code) = phase {
                        count[i] += 1;
                        if exhausted[i] == 0 && code == CheckpointPhase::Exhausted.code() {
                            exhausted[i] = replay.used;
                        }
                        if strong[i] == 0
                            && [
                                CheckpointPhase::ReserveCritical,
                                CheckpointPhase::Exhausted,
                                CheckpointPhase::OverBudget,
                            ]
                            .iter()
                            .any(|p| p.code() == code)
                        {
                            strong[i] = replay.used;
                        }
                    }
                }
            }
        }
        let length = replay.used;
        assert!(exhausted[1] == 0 || exhausted[1] >= 125);
        assert!(strong[1] == 0 || strong[1] >= 120);
        assert!(replay.budget >= 125);
        if length > 125 && (exhausted[1] == 0 || exhausted[1] >= length) {
            avoided += 1;
        }
        let steps = durations
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join("|");
        println!(
            "dtb_csv,{id},{n},{length},{},{},{},{},{},{},{changes},{peak},{last_forecast},{identical},{steps}",
            exhausted[0], exhausted[1], strong[0], strong[1], count[0], count[1]
        );
    }
    assert!(avoided > 0, "至少应有一条长任务避免提前发出耗尽提醒");
}
