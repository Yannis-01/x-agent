//! Normalization, authorization, and execution hooks.

mod support;

use std::sync::{Arc, Mutex};

use cmdline_contracts::{
    AuthorizationDecision, AuthorizedInvocation, CommandAuthorizeEvent, CommandDispatchEvent,
    CommandNormalizeEvent,
};
use cordis_plugin_sdk::Listener;
use support::Fixture;

#[tokio::test]
async fn sdv_normalize_then_authorize() {
    for valid in [true, false] {
        let mut fixture = Fixture::new(&["inspect", "show", "a"]).await;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let history = seen.clone();
        fixture
            .on::<CommandNormalizeEvent>(Listener::<CommandNormalizeEvent>::around(
                move |_, mut intent, next| {
                    history.lock().unwrap().push("normalize");
                    if valid {
                        intent.positionals.insert("item".into(), "b".into());
                    } else {
                        intent.positionals.remove("item");
                    }
                    Box::pin(async move { next.run(intent).await })
                },
            ))
            .await;
        let history = seen.clone();
        fixture
            .on::<CommandAuthorizeEvent>(Listener::<CommandAuthorizeEvent>::around(
                move |_, call, next| {
                    history.lock().unwrap().push("authorize");
                    assert_eq!(call.intent().positionals["item"], "b");
                    Box::pin(async move { next.run(call).await })
                },
            ))
            .await;
        let history = seen.clone();
        fixture
            .on::<CommandDispatchEvent>(Listener::<CommandDispatchEvent>::around(
                move |_, call, next| {
                    history.lock().unwrap().push("execute");
                    assert_eq!(call.intent().positionals["item"], "b");
                    Box::pin(async move { next.run(call).await })
                },
            ))
            .await;
        fixture.start().await;
        if valid {
            assert_eq!(fixture.exit_code().await, 0, "{}", fixture.stderr.text());
            assert_eq!(fixture.stdout.text(), "b\n");
            assert_eq!(*seen.lock().unwrap(), ["normalize", "authorize", "execute"]);
        } else {
            assert_eq!(fixture.exit_code().await, 1);
            assert!(fixture.stdout.text().is_empty());
            assert_eq!(*seen.lock().unwrap(), ["normalize"]);
        }
        fixture.stop().await;
    }
}

/// SDV for authorization output and refusal before dispatch.
///
/// # Brief
/// Print and flush a prompt, then deny the command in text and JSON modes.
#[tokio::test]
async fn sdv_authorization_abort() {
    for json in [false, true] {
        let mut args = vec!["inspect", "show", "x"];
        if json {
            args.push("--output-format=json");
        }
        let mut fixture = Fixture::new(&args).await;
        let prompts = if json {
            &fixture.stderr
        } else {
            &fixture.stdout
        }
        .clone();
        fixture
            .on::<CommandAuthorizeEvent>(Listener::<CommandAuthorizeEvent>::around(
                move |_, call, _| {
                    call.console().write("Complete sign-in\n").unwrap();
                    assert_eq!(prompts.text(), "Complete sign-in\n");
                    assert!(prompts.flushed());
                    Box::pin(async { AuthorizationDecision::abort("test authorization refusal") })
                },
            ))
            .await;
        let dispatched = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = dispatched.clone();
        fixture
            .on::<CommandDispatchEvent>(Listener::around(move |_, call, next| {
                observed.store(true, std::sync::atomic::Ordering::Relaxed);
                Box::pin(async move { next.run(call).await })
            }))
            .await;
        fixture.start().await;
        assert_eq!(fixture.exit_code().await, 1, "{}", fixture.stderr.text());
        assert!(!dispatched.load(std::sync::atomic::Ordering::Relaxed));
        if json {
            let stdout: serde_json::Value = serde_json::from_str(&fixture.stdout.text()).unwrap();
            assert_eq!(stdout["error"]["code"], "cli.authorization_denied");
            assert_eq!(stdout["error"]["message"], "test authorization refusal");
            assert_eq!(fixture.stderr.text(), "Complete sign-in\n");
        } else {
            assert_eq!(fixture.stdout.text(), "Complete sign-in\n");
            assert_eq!(fixture.stderr.text(), "test authorization refusal\n");
        }
        assert!(fixture.stderr.flushed());
        fixture.stop().await;
    }
}

/// SDV for a required, visible reason when authorization stops a command.
///
/// # Brief
/// Construct a refusal with an empty or whitespace-only reason.
#[test]
fn sdv_authorization_rejects_blank_reason() {
    for reason in ["", " \r\n\t"] {
        assert!(AuthorizationDecision::abort(reason).is_err());
    }
}

/// SDV for the product's authorization exemptions.
///
/// # Brief
/// Install a denying listener and exercise public flags and regular commands.
#[tokio::test]
async fn sdv_only_configured_help_and_version_skip_authorization() {
    for (args, expected) in [
        (&["--help"][..], 0),
        (&["-h"][..], 0),
        (&["--version"][..], 0),
        (&["-V"][..], 0),
        (&["--object"][..], 1),
        (&["inspect", "show", "x"][..], 1),
    ] {
        let mut fixture = Fixture::new(args).await;
        fixture
            .on::<CommandAuthorizeEvent>(Listener::around(|_, _, _| {
                Box::pin(async { AuthorizationDecision::abort("denied") })
            }))
            .await;
        fixture
            .start_with_authorization_exemptions(&["test.help", "test.version", "test.object"])
            .await;
        assert_eq!(fixture.exit_code().await, expected, "{args:?}");
        fixture.stop().await;
    }
}

#[tokio::test]
async fn sdv_dispatch_wrapper() {
    for replace in [false, true] {
        let mut fixture = Fixture::new(&["inspect", "show", "x"]).await;
        fixture
            .on::<CommandDispatchEvent>(Listener::<CommandDispatchEvent>::around(
                move |_, call, next| {
                    Box::pin(async move {
                        let target = if replace {
                            let mut intent = call.intent().clone();
                            intent.positionals.insert("item".into(), "changed".into());
                            Arc::new(AuthorizedInvocation::new(intent))
                        } else {
                            call
                        };
                        let result = match next.run(target).await? {
                            Ok(value) => value,
                            Err(error) => return Ok(Err(error)),
                        };
                        assert_eq!(result.display, "x");
                        Ok(Ok(cmdline_contracts::CommandResult::new(
                            result.data,
                            "wrapped",
                        )))
                    })
                },
            ))
            .await;
        fixture.start().await;
        if replace {
            assert_eq!(fixture.exit_code().await, 2);
            assert!(fixture.stdout.text().is_empty());
            assert!(fixture.stderr.text().contains("authorized invocation"));
        } else {
            assert_eq!(fixture.exit_code().await, 0, "{}", fixture.stderr.text());
            assert_eq!(fixture.stdout.text(), "wrapped\n");
        }
        fixture.stop().await;
    }
}
