#[path = "support/directory.rs"]
#[allow(dead_code)]
mod directory;
#[path = "support/runtime.rs"]
mod runtime_support;
#[path = "support/glob.rs"]
mod support;
use serde_json::json;
use support::*;
use tool_execution_contracts::*;

fn assert_glob_failure(invocation: &ToolInvocationResult, detail: &str) {
    assert_execution_failure(
        invocation,
        ToolRuntimeError::Execution {
            detail: detail.to_owned(),
        },
    );
}

#[tokio::test]
async fn an_explicit_file_root_cannot_bypass_the_pattern_or_trusted_deny() {
    let f = Fixture::configured(|options| options.deny_globs.push("secret/**".into())).await;
    f.file("visible.txt", 1);
    f.file("secret/private.txt", 2);
    // rg treats an explicit file operand differently from directory traversal:
    // it admits the file even when both positive and negative globs exclude it.
    // Exercise that real behavior through the actual Runtime and native port.
    let excluded_by_pattern = f
        .invoke(json!({"pattern":"*.absent","path":"visible.txt"}))
        .await;
    let excluded_by_deny = f
        .invoke(json!({"pattern":"*.txt","path":"secret/private.txt"}))
        .await;
    f.close().await;

    for outcome in [excluded_by_pattern, excluded_by_deny] {
        assert_glob_failure(&outcome, "Glob search root must be a directory");
    }
}

#[tokio::test]
async fn file_roots_are_rejected_while_directory_and_absolute_pattern_queries_still_work() {
    let f = Fixture::new().await;
    f.file("visible.txt", 1);
    let file_root = f
        .invoke(json!({"pattern":"*.txt","path":"visible.txt"}))
        .await;
    let directory = f.invoke(json!({"pattern":"*.txt","path":"."})).await;
    let absolute = f
        .invoke(json!({"pattern":f.root.path().join("*.txt").to_str().unwrap()}))
        .await;
    f.close().await;
    assert_glob_failure(&file_root, "Glob search root must be a directory");
    assert_eq!(paths(&directory), ["visible.txt"]);
    assert_eq!(paths(&absolute), ["visible.txt"]);
}

#[tokio::test]
async fn real_rg_returns_oldest_paths_across_directories_and_freezes_effective_input() {
    let f = Fixture::new().await;
    f.file("root-new.txt", 30);
    f.file("nested/old.txt", 10);
    f.file("nested/middle.txt", 20);
    let original = json!({"pattern":"**/*.txt"});
    let call = runtime_support::call("Glob", original.clone());
    let ready = f.runtime.ready(call, f.runtime.call_context()).await;
    assert_eq!(ready.data().call().arguments, original);
    assert_eq!(
        ready.data().effective_arguments()["path"],
        f.root.path().to_str().unwrap()
    );
    assert_eq!(
        f.runtime.service.execution_mode(&ready).unwrap(),
        ToolExecutionMode::Parallel
    );
    let outcome = f.runtime.service.invoke(ready).await.unwrap();
    assert_eq!(
        paths(&outcome),
        ["nested/old.txt", "nested/middle.txt", "root-new.txt"]
    );
    assert_eq!(
        result(&outcome).content,
        "\"nested/old.txt\"\n\"nested/middle.txt\"\n\"root-new.txt\""
    );
    assert_eq!(
        result(&outcome).structured,
        Some(json!({
            "paths": ["nested/old.txt", "nested/middle.txt", "root-new.txt"],
            "truncated": false,
        }))
    );
    assert!(!result(&outcome).truncated);
    let absolute = f
        .root
        .path()
        .join("nested")
        .join("*.txt")
        .to_string_lossy()
        .replace('\\', "/");
    let outcome = f.invoke(json!({"pattern":absolute})).await;
    assert_eq!(paths(&outcome), ["old.txt", "middle.txt"]);
    let outcome = f
        .invoke(json!({"pattern":"*.txt","path":"nested/./"}))
        .await;
    assert_eq!(paths(&outcome), ["old.txt", "middle.txt"]);
    f.close().await;
}
#[tokio::test]
async fn closed_schema_and_nul_reject_without_starting_a_native_process() {
    let f = Fixture::new().await;
    for arguments in [
        json!({}),
        json!({"pattern":1}),
        json!({"pattern":"*","path":null}),
        json!({"pattern":"*","path":""}),
        json!({"pattern":"*","extra":true}),
        json!({"pattern":""}),
        json!({"pattern":"a\0b"}),
        json!({"pattern":"*","path":"a\0b"}),
        json!({"pattern":"!*.txt"}),
    ] {
        let outcome = f.invoke(arguments).await;
        assert!(
            matches!(
                outcome.outcome(),
                Err(ToolRuntimeError::InvalidInput { .. })
            ),
            "{:?}",
            outcome.outcome()
        );
        assert_eq!(outcome.execution(), ToolExecutionState::NotStarted);
    }
    assert_eq!(f.native.snapshot().released_total, 0);
    assert_eq!(f.native.snapshot().occupied, 0);
    f.close().await;
}
#[tokio::test]
async fn real_rg_applies_hidden_ignore_heavy_and_trusted_deny_rules() {
    let f = Fixture::configured(|options| options.deny_globs.push("**/secret/**".into())).await;
    for path in [
        "visible.txt",
        ".hidden.txt",
        "ignored.txt",
        "secret/private.txt",
        "node_modules/heavy.txt",
        "nested/target/heavy.txt",
    ] {
        f.file(path, 10);
    }
    std::fs::write(f.root.path().join(".ignore"), "ignored.txt\n").unwrap();
    let outcome = f.invoke(json!({"pattern":"**/*.txt"})).await;
    let found = paths(&outcome);
    assert_eq!(found.len(), 3);
    for expected in ["visible.txt", ".hidden.txt", "ignored.txt"] {
        assert!(found.contains(&expected.to_owned()));
    }
    f.close().await;
    let f = Fixture::configured(|options| {
        options.hidden = false;
        options.no_ignore = false;
        options.follow = false;
    })
    .await;
    for path in ["visible.txt", ".hidden.txt", "ignored.txt"] {
        f.file(path, 10);
    }
    std::fs::write(f.root.path().join(".ignore"), "ignored.txt\n").unwrap();
    assert_eq!(
        paths(f.invoke(json!({"pattern":"**/*.txt"})).await.as_ref()),
        ["visible.txt"]
    );
    f.close().await;
}
#[tokio::test]
async fn oldest_hundred_survive_bounded_tail_capture_and_empty_is_not_an_error() {
    let f = Fixture::configured(|options| {
        options.max_output_bytes = std::num::NonZeroUsize::new(2000).unwrap()
    })
    .await;
    for index in 0..240 {
        f.file(&format!("文档-{index:03}.txt"), index);
    }
    let outcome = f.invoke(json!({"pattern":"*.txt"})).await;
    assert_eq!(
        paths(&outcome),
        (0..100)
            .map(|index| format!("文档-{index:03}.txt"))
            .collect::<Vec<_>>()
    );
    assert!(result(&outcome).truncated);
    assert_eq!(
        result(&outcome).structured.as_ref().unwrap()["truncated"],
        true
    );
    assert!(result(&outcome).content.contains("more files"));
    let empty = f.invoke(json!({"pattern":"*.absent"})).await;
    assert_eq!(result(&empty).content, "No files found");
    assert!(paths(&empty).is_empty());
    assert!(!result(&empty).truncated);
    f.close().await;
}

#[tokio::test]
async fn deny_coordinates_survive_model_path_and_absolute_pattern_changes() {
    let f = Fixture::configured(|options| options.deny_globs.push("secret/**".into())).await;
    f.file("secret/private.txt", 1);
    f.file("public.txt", 2);
    for args in [
        json!({"pattern":"*.txt","path":"secret"}),
        json!({"pattern":f.root.path().join("secret/*.txt").to_str().unwrap()}),
    ] {
        assert!(paths(f.invoke(args).await.as_ref()).is_empty());
    }
    #[cfg(windows)]
    {
        let verbatim = format!("\\\\?\\{}", f.root.path().join("secret").display());
        assert!(
            paths(
                f.invoke(json!({"pattern":"*.txt","path":verbatim}))
                    .await
                    .as_ref()
            )
            .is_empty()
        );
    }
    assert_eq!(
        paths(f.invoke(json!({"pattern":"**/*.txt"})).await.as_ref()),
        ["public.txt"]
    );
    f.close().await;
    let f = Fixture::configured(|options| {
        options.cwd.push("scope[1]");
        std::fs::create_dir(&options.cwd).unwrap();
        options.deny_globs.push("secret/**".into());
    })
    .await;
    f.file("scope[1]/secret/private.txt", 1);
    f.file("scope[1]/public.txt", 2);
    f.file("outside.txt", 3);
    assert_eq!(
        paths(
            f.invoke(json!({"pattern":"*.txt","path":".."}))
                .await
                .as_ref()
        ),
        ["scope[1]/public.txt", "outside.txt"]
    );
    f.close().await;
}

#[tokio::test]
async fn insufficient_capture_and_incomplete_visibility_are_errors_not_empty_results() {
    let f = Fixture::configured(|options| {
        options.max_output_bytes = std::num::NonZeroUsize::new(32).unwrap()
    })
    .await;
    for index in 0..110 {
        f.file(&format!("file-{index}.txt"), index);
    }
    let outcome = f.invoke(json!({"pattern":"*.txt"})).await;
    assert_glob_failure(&outcome, "Glob output capture is too small");
    f.close().await;
    let f = Fixture::configured(|options| {
        options.max_output_bytes = std::num::NonZeroUsize::new(50).unwrap();
        options.no_ignore = false;
    })
    .await;
    for index in 0..110 {
        f.file(&format!("file-{index}.other"), index);
    }
    f.file("wanted.txt", 1);
    let outcome = f.invoke(json!({"pattern":"wanted.txt"})).await;
    assert_glob_failure(&outcome, "Glob visibility enumeration exceeds");
    assert_eq!(f.native.snapshot().released_total, 2);
    f.close().await;
}

#[tokio::test]
async fn real_engine_failures_and_native_protocol_faults_are_structured_errors() {
    let f = Fixture::new().await;
    let invalid = f.invoke(json!({"pattern":"[unterminated"})).await;
    assert_glob_failure(&invalid, "Glob engine exited");
    f.close().await;
    let f = Fixture::configured(|options| {
        options.program = options.cwd.join("definitely-missing-rg").into_os_string()
    })
    .await;
    let missing = f.invoke(json!({"pattern":"*.txt"})).await;
    assert_execution_failure(&missing, ToolRuntimeError::Unavailable);
    assert_eq!(f.native.snapshot().released_total, 0);
    f.close().await;
    let f = Fixture::fault("exit", |_| {}).await;
    for mode in ["exit", "bad-utf8", "incomplete"] {
        std::fs::write(f.root.path().join("engine-mode.control"), mode).unwrap();
        let outcome = f.invoke(json!({"pattern":"*.txt"})).await;
        let detail = match mode {
            "exit" => "Glob engine exited",
            "bad-utf8" => "Glob engine path is not UTF-8",
            _ => "Glob engine returned an incomplete NUL record",
        };
        assert_glob_failure(&outcome, detail);
    }
    f.close().await;
    let f = Fixture::fault("visibility-error", |options| options.no_ignore = false).await;
    let outcome = f.invoke(json!({"pattern":"*.txt"})).await;
    assert_glob_failure(&outcome, "Glob engine exited");
    assert_eq!(f.native.snapshot().released_total, 2);
    f.close().await;
}

#[tokio::test]
async fn real_before_policies_observe_the_same_frozen_input_and_ask_never_starts_rg() {
    use codeagent_plugin_tool_runtime::{ToolBeforePolicyConfig, ToolBeforePolicyPlugin};
    use std::sync::{Arc, Mutex};
    for decision in [
        PreToolDecision::Allow,
        PreToolDecision::Deferred {
            reason: "later".into(),
        },
        PreToolDecision::Deny {
            code: None,
            reason: "deny".into(),
        },
        PreToolDecision::Ask {
            reason: "ask".into(),
        },
    ] {
        let f = Fixture::new().await;
        f.file("nested/file.txt", 1);
        let seen = Arc::new(Mutex::new(None));
        let observed = seen.clone();
        let verdict = decision.clone();
        let policy = f
            .runtime
            .context
            .plugin(
                ToolBeforePolicyPlugin,
                ToolBeforePolicyConfig {
                    id: ToolPolicyId::new(),
                    scope: f.runtime.authority.root_scope(),
                    priority: 0,
                    middleware: vec![],
                    evaluator: Arc::new(move |input| {
                        *observed.lock().unwrap() = Some((
                            input.call().arguments.clone(),
                            input.effective_arguments().clone(),
                        ));
                        let verdict = verdict.clone();
                        Box::pin(async move { Ok(verdict) })
                    }),
                },
            )
            .await
            .unwrap();
        let args = json!({"pattern":"*.txt","path":"nested/./"});
        let outcome = f.invoke(args.clone()).await;
        let (original, effective) = seen.lock().unwrap().clone().unwrap();
        assert_eq!(original, args);
        assert_eq!(outcome.effective_arguments(), Some(&effective));
        assert_eq!(
            effective["path"],
            f.root.path().join("nested").to_str().unwrap()
        );
        match decision {
            PreToolDecision::Allow => assert_eq!(paths(&outcome), ["file.txt"]),
            PreToolDecision::Deny { .. } => {
                assert!(matches!(outcome.outcome(), Ok(ToolOutcome::Denied { .. })))
            }
            PreToolDecision::Ask { .. } => {
                assert_eq!(outcome.outcome(), &Err(ToolRuntimeError::Unavailable))
            }
            PreToolDecision::Deferred { .. } => {
                assert!(matches!(
                    outcome.outcome(),
                    Ok(ToolOutcome::Deferred { .. })
                ))
            }
        }
        assert_eq!(
            f.native.snapshot().released_total,
            u64::from(matches!(decision, PreToolDecision::Allow))
        );
        policy.dispose().await.unwrap();
        f.close().await;
    }
}

#[tokio::test]
async fn trusted_glob_configuration_rejects_unrepresentable_limits_and_invalid_exclusions() {
    use codeagent_plugin_tool_fs_search::{GlobConfig, GlobPlugin};
    let f = Fixture::new().await;
    for which in 0..5 {
        let mut options = f.options.clone();
        match which {
            0 => options.timeout = std::time::Duration::MAX,
            1 => options.termination_grace = std::time::Duration::ZERO,
            2 => options.cwd = "relative".into(),
            3 => options.deny_globs.push("!reenable".into()),
            _ => options.program = std::ffi::OsString::from("invalid\0engine"),
        }
        assert!(
            cordis_plugin_sdk::PreparedPlugin::prepare(
                GlobPlugin,
                GlobConfig {
                    scope: f.runtime.authority.root_scope(),
                    registration: runtime_support::options(),
                    options,
                    required_rewrite: ToolInputRewriteRegistration::new(
                        f.runtime.authority.root_scope(),
                        0
                    ),
                }
            )
            .is_err()
        );
    }
    assert_eq!(f.native.snapshot().released_total, 0);
    f.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn nul_protocol_preserves_newline_names_and_follow_is_explicit() {
    use std::os::unix::fs::symlink;
    let f = Fixture::configured(|options| options.follow = false).await;
    f.file("source/line\nbreak.txt", 1);
    symlink(f.root.path().join("source"), f.root.path().join("link")).unwrap();
    assert_eq!(
        paths(f.invoke(json!({"pattern":"**/*.txt"})).await.as_ref()),
        ["source/line\nbreak.txt"]
    );
    f.close().await;
    let f = Fixture::configured(|options| options.follow = true).await;
    f.file("source/file.txt", 1);
    symlink(f.root.path().join("source"), f.root.path().join("link")).unwrap();
    let found = paths(f.invoke(json!({"pattern":"**/*.txt"})).await.as_ref());
    assert_eq!(found.len(), 2);
    assert!(found.contains(&"source/file.txt".into()));
    assert!(found.contains(&"link/file.txt".into()));
    f.close().await;
}
#[tokio::test]
async fn real_rg_preserves_unicode_and_special_names_as_data_without_shell_interpolation() {
    let f = Fixture::new().await;
    let names = [
        "空 格.txt",
        "-leading.txt",
        "$(not-a-command).txt",
        "semi;colon.txt",
        "quote'file.txt",
    ];
    for (index, name) in names.iter().enumerate() {
        f.file(name, index as u64);
    }
    let outcome = f.invoke(json!({"pattern":"*.txt"})).await;
    assert_eq!(paths(&outcome), names);
    let injected = f
        .invoke(json!({"pattern":"*.txt; touch should-not-exist"}))
        .await;
    assert!(paths(&injected).is_empty());
    assert!(!f.root.path().join("should-not-exist").exists());
    f.close().await;
}

#[tokio::test]
async fn parallel_workspaces_have_independent_glob_roots_and_deny_rules() {
    let f = Fixture::configured(|o| o.deny_globs.push("secret/**".into())).await;
    f.file("a/here.txt", 1);
    f.file("a/secret/not_visible.txt", 2);
    f.file("b/there.txt", 3);
    f.file("shared.txt", 4);
    let search = |root: &str| {
        let mut request = f.runtime.call_context().request().clone();
        request.workspace_id = Some(f.root.path().join(root).to_str().unwrap().to_owned().into());
        let context = ToolCallContext::new(request, f.runtime.policy()).unwrap();
        f.runtime.invoke(
            runtime_support::call("Glob", json!({"pattern":"**/*.txt"})),
            context,
        )
    };
    let (a, b) = tokio::join!(search("a"), search("b"));
    assert_eq!(paths(&a), ["here.txt"]);
    assert_eq!(paths(&b), ["there.txt"]);
    f.close().await;
}
