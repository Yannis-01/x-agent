//! SDV: load/history/scan_recovery/scan_publishable read committed facts only,
//! with stable order and bounded pages (storage_and_policy.md 3.8).

#[macro_use]
#[path = "support/mod.rs"]
mod support;

use agent_runtime_contracts::agent_kernel::{HistoryQuery, LoadRun, PublishScan, RecoveryScan};
use core_contracts::TurnId;
use core_contracts::agent_kernel::{CommitSeq, DurableFact, KernelErrorCode, RunId, RunTerminal};
use support::*;

async fn seeded<S: RunStore + ExecutionGrantMirrorWriter>(store: &S) {
    let lease = admit(store, "turn-1", "run-1", "op-admit").await;
    store
        .commit(commit_request(
            "turn-1",
            "run-1",
            "op-batch",
            lease.fencing_token.0,
            1,
            vec![
                new_fact("fact-prepared-1", call_prepared("call-1")),
                new_fact("fact-prepared-2", call_prepared("call-2")),
                new_fact("fact-reply", reply(&["call-1", "call-2"])),
            ],
        ))
        .await
        .unwrap();
}

// covers: AK-F-016
sdv_dual!(history_pages_are_bounded_and_contiguous, store, {
    seeded(&store).await;
    let first = store
        .history(HistoryQuery {
            turn_id: TurnId::new("turn-1"),
            run_id: None,
            after_commit_seq: None,
            limit: 2,
        })
        .await
        .unwrap();
    assert_eq!(first.facts.len(), 2);
    assert_eq!(first.next, Some(CommitSeq(2)));
    let second = store
        .history(HistoryQuery {
            turn_id: TurnId::new("turn-1"),
            run_id: None,
            after_commit_seq: first.next,
            limit: 2,
        })
        .await
        .unwrap();
    assert_eq!(
        second
            .facts
            .iter()
            .map(|f| f.commit_seq.0)
            .collect::<Vec<u64>>(),
        vec![3, 4]
    );
    assert_eq!(second.next, None);
    let zero = store
        .history(HistoryQuery {
            turn_id: TurnId::new("turn-1"),
            run_id: None,
            after_commit_seq: None,
            limit: 0,
        })
        .await
        .unwrap_err();
    assert_eq!(zero.code, KernelErrorCode::InvalidInput);
});

// covers: AK-F-016
sdv_dual!(history_run_filter_isolates_runs, store, {
    seeded(&store).await;
    let filtered = store
        .history(HistoryQuery {
            turn_id: TurnId::new("turn-1"),
            run_id: Some(RunId::new("run-1")),
            after_commit_seq: None,
            limit: 100,
        })
        .await
        .unwrap();
    assert_eq!(filtered.facts.len(), 4);
    let other = store
        .history(HistoryQuery {
            turn_id: TurnId::new("turn-1"),
            run_id: Some(RunId::new("run-absent")),
            after_commit_seq: None,
            limit: 100,
        })
        .await
        .unwrap();
    assert!(other.facts.is_empty());
});

// covers: AK-F-014
sdv_dual!(publish_scan_locates_by_turn_and_after_commit_seq, store, {
    seeded(&store).await;
    let page = store
        .scan_publishable(PublishScan {
            turn_id: TurnId::new("turn-1"),
            after: Some(CommitSeq(1)),
            limit: 2,
        })
        .await
        .unwrap();
    assert_eq!(
        page.facts
            .iter()
            .map(|f| f.commit_seq.0)
            .collect::<Vec<u64>>(),
        vec![2, 3]
    );
    assert_eq!(page.next, Some(CommitSeq(3)));
    let empty = store
        .scan_publishable(PublishScan {
            turn_id: TurnId::new("turn-absent"),
            after: None,
            limit: 10,
        })
        .await
        .unwrap();
    assert!(empty.facts.is_empty());
    assert_eq!(empty.next, None);
});

sdv_dual!(
    recovery_scan_is_stable_bounded_and_excludes_terminated_runs,
    store,
    {
        admit(&store, "turn-a", "run-b", "op-admit").await;
        admit(&store, "turn-b", "run-a", "op-admit").await;
        let lease = admit(&store, "turn-c", "run-c", "op-admit").await;
        store
            .commit(commit_request(
                "turn-c",
                "run-c",
                "op-terminal",
                lease.fencing_token.0,
                1,
                vec![new_fact(
                    "fact-terminal",
                    DurableFact::RunTerminal {
                        terminal: RunTerminal::Completed,
                    },
                )],
            ))
            .await
            .unwrap();
        let all = store
            .scan_recovery(RecoveryScan {
                after: None,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(
            all.runs
                .iter()
                .map(|handle| handle.run_id.as_str())
                .collect::<Vec<&str>>(),
            vec!["run-a", "run-b"]
        );
        assert_eq!(all.next, None);
        let first = store
            .scan_recovery(RecoveryScan {
                after: None,
                limit: 1,
            })
            .await
            .unwrap();
        assert_eq!(first.runs.len(), 1);
        assert_eq!(first.runs[0].run_id.as_str(), "run-a");
        assert_eq!(first.next, Some(RunId::new("run-a")));
        let second = store
            .scan_recovery(RecoveryScan {
                after: first.next,
                limit: 1,
            })
            .await
            .unwrap();
        assert_eq!(second.runs[0].run_id.as_str(), "run-b");
        assert_eq!(second.next, None);
    }
);

sdv_dual!(
    load_reflects_the_current_revision_and_missing_runs_fail,
    store,
    {
        seeded(&store).await;
        let snapshot = store
            .load(LoadRun {
                turn_id: TurnId::new("turn-1"),
                run_id: RunId::new("run-1"),
            })
            .await
            .unwrap();
        assert_eq!(snapshot.revision, 2);
        assert_eq!(snapshot.handle.accepted_revision, 1);
        assert_eq!(snapshot.binding, binding());
        let missing = store
            .load(LoadRun {
                turn_id: TurnId::new("turn-1"),
                run_id: RunId::new("run-absent"),
            })
            .await
            .unwrap_err();
        assert_eq!(missing.code, KernelErrorCode::RunNotFound);
    }
);
