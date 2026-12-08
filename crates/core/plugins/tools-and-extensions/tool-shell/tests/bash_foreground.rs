#[path = "support/fixture.rs"]
mod fixture;
#[path = "support/shell_environment.rs"]
mod shell_environment;

use codeagent_plugin_tool_shell::BASH_TOOL_NAME;
use shell_contracts::*;
use tool_execution_contracts::*;

use fixture::*;

#[tokio::test]
async fn bash_runs_foreground_command_with_cwd_env_and_merged_output() {
    let f = Fixture::configured(
        ShellKind::Bash,
        |options, _| {
            options
                .env
                .insert("SHELL_PROBE".into(), Some("显式 'quoted'".into()));
        },
        Some(PreToolDecision::Allow),
    )
    .await;
    let invocation = f
        .service
        .prepare(
            call(
                BASH_TOOL_NAME,
                serde_json::json!({"command": "printf 'out:'; printf '%s' \"$SHELL_PROBE\"; printf ':err' >&2; printf ':%s' \"${PWD##*/}\"; exit 7", "description": "probe"}),
            ),
            call_context(&f),
        )
        .await
        .unwrap();
    let invocation = match invocation {
        ToolPreparation::Ready(prepared) => f.service.invoke(prepared).await.unwrap(),
        ToolPreparation::Finished(result) => result,
    };
    let output = result(&invocation);
    // 对齐参考实现 commandSemantics：非零退出即失败。
    assert!(output.is_error);
    let structured = output.structured.as_ref().unwrap();
    assert_eq!(structured["exit_code"], 7);
    assert_eq!(structured["stderr"], "");
    let expected = format!(
        "out:显式 'quoted':err:{}",
        f.root.path().file_name().unwrap().to_string_lossy()
    );
    assert_eq!(structured["stdout"], expected);
    assert!(output.content.ends_with("Exit code 7"));
    assert_eq!(f.seen.lock().unwrap().len(), 1);
    assert_eq!(
        f.seen.lock().unwrap()[0].effective_arguments()["timeout"],
        120000
    );
    assert_eq!(
        f.seen.lock().unwrap()[0].call().arguments["description"],
        "probe"
    );
    close(f).await;
}

#[tokio::test]
async fn bash_before_policy_deny_blocks_native_execution() {
    let f = Fixture::configured(
        ShellKind::Bash,
        |_, _| {},
        Some(PreToolDecision::Deny {
            reason: "blocked".into(),
        }),
    )
    .await;
    let invocation = invoke(
        &f,
        call(
            BASH_TOOL_NAME,
            serde_json::json!({"command": "printf leaked > leaked.txt"}),
        ),
    )
    .await;
    assert!(matches!(
        invocation.outcome(),
        Ok(ToolOutcome::Denied { .. })
    ));
    assert!(!f.root.path().join("leaked.txt").exists());
    close(f).await;
}

#[tokio::test]
async fn bash_without_before_policy_rejects_required_producer() {
    let f = Fixture::missing_policy_for(ShellKind::Bash).await;
    let invocation = invoke(
        &f,
        call(BASH_TOOL_NAME, serde_json::json!({"command": "printf x"})),
    )
    .await;
    assert!(matches!(
        invocation.outcome(),
        Err(ToolRuntimeError::Unavailable)
    ));
    close(f).await;
}

#[tokio::test]
async fn bash_invalid_input_is_rejected_before_policy() {
    let f = Fixture::new().await;
    let invocation = invoke(&f, call(BASH_TOOL_NAME, serde_json::json!({"command": ""}))).await;
    assert!(matches!(
        invocation.outcome(),
        Err(ToolRuntimeError::InvalidInput { .. })
    ));
    assert!(f.seen.lock().unwrap().is_empty());
    close(f).await;
}

#[tokio::test]
async fn bash_timeout_is_bounded_and_reports_timed_out() {
    let f = Fixture::new().await;
    let started = std::time::Instant::now();
    let invocation = invoke(
        &f,
        call(
            BASH_TOOL_NAME,
            serde_json::json!({"command": "printf ready > started; while :; do :; done", "timeout": 300}),
        ),
    )
    .await;
    let elapsed = started.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(5));
    match invocation.outcome() {
        Ok(ToolOutcome::Completed(result)) => {
            assert!(result.is_error);
            assert_eq!(result.structured.as_ref().unwrap()["timed_out"], true);
        }
        other => panic!("expected timed-out completion, got {other:?}"),
    }
    close(f).await;
}
