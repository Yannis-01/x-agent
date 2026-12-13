use super::*;
use crate::executor::process_tree::ProcessTree;
use std::time::Duration;

async fn naturally_finished_tree(script: &str) -> ProcessTree {
    codeagent_environment_host::ensure_test_host();
    let root = std::env::var_os("SystemRoot").unwrap();
    let mut command = tokio::process::Command::new(
        std::path::PathBuf::from(root)
            .join("System32")
            .join("cmd.exe"),
    );
    command.env_clear();
    for (key, value) in crate::executor::LocalSubprocessExecutor::effective_environment(
        &subprocess_contracts::SubprocessEnvironment::new(),
    ) {
        if let Some(value) = value {
            command.env(key, value);
        }
    }
    command
        .args(["/D", "/C", script])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true);
    let (mut child, tree, startup_error) = ProcessTree::spawn(&mut command).unwrap();
    drop(command);
    assert!(startup_error.is_none(), "{startup_error:?}");
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status}");
    tree
}

#[tokio::test]
async fn delayed_new_notifications_confirm_naturally_finished_short_lived_descendants() {
    // Do not observe the port until after the root reaped every short-lived
    // child. This exercises late NEW delivery without a production delay.
    let tree = naturally_finished_tree("for /L %i in (1,1,24) do @cmd /D /C exit 0").await;
    let accounting = accounting(&tree.job).unwrap();
    assert!(
        accounting.TotalProcesses >= 25,
        "the fixture must create all 24 native descendants"
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while !tree.confirmed().unwrap() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{}", tree.confirmation_detail()));
    let ledger = tree.receipts.ledger.lock().unwrap();
    assert_eq!(ledger.received, u64::from(accounting.TotalProcesses));
    assert_eq!(ledger.proved, u64::from(accounting.TotalProcesses));
    assert!(ledger.pending.is_empty());
}

#[tokio::test]
async fn job_zero_cannot_release_after_missing_or_extra_new_coverage() {
    let tree = naturally_finished_tree("exit 0").await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while !tree.confirmed().unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(accounting(&tree.job).unwrap().ActiveProcesses, 0);
    let total = u64::from(accounting(&tree.job).unwrap().TotalProcesses);
    {
        let mut ledger = tree.receipts.ledger.lock().unwrap();
        assert_eq!((ledger.received, ledger.proved), (total, total));
        ledger.received = total - 1;
        ledger.proved = total - 1;
    }
    assert!(
        !tree.confirmed().unwrap(),
        "a missing notification remains unconfirmed despite Job zero"
    );
    {
        let mut ledger = tree.receipts.ledger.lock().unwrap();
        ledger.received = total + 1;
        ledger.proved = total + 1;
    }
    assert!(
        tree.confirmed().is_err(),
        "extra notification counts must fail closed"
    );
}

#[tokio::test]
async fn counter_overflow_and_regression_stay_failed_instead_of_panicking_or_releasing() {
    let tree = naturally_finished_tree("exit 0").await;
    tree.receipts.ledger.lock().unwrap().received = u64::MAX;
    assert!(tree.observe().is_err());
    assert!(tree.confirmed().is_err());

    let tree = naturally_finished_tree("exit 0").await;
    let total = u64::from(accounting(&tree.job).unwrap().TotalProcesses);
    tree.receipts.ledger.lock().unwrap().last_total = Some(total + 1);
    assert!(tree.confirmed().is_err());
    tree.receipts.ledger.lock().unwrap().last_total = Some(total);
    assert!(
        tree.confirmed().is_err(),
        "an exhausted/regressed lifetime counter cannot regain a success receipt"
    );
}
