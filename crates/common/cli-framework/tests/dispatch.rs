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

#[tokio::test]
async fn sdv_authorization_abort() {
    let mut fixture = Fixture::new(&["inspect", "show", "x"]).await;
    fixture
        .on::<CommandAuthorizeEvent>(Listener::around(|_, _, _| {
            Box::pin(async {
                Ok(AuthorizationDecision::Abort(
                    "test authorization refusal".into(),
                ))
            })
        }))
        .await;
    fixture.start().await;
    assert_eq!(fixture.exit_code().await, 1, "{}", fixture.stderr.text());
    assert!(fixture.stdout.text().is_empty());
    assert!(fixture.stderr.text().contains("test authorization refusal"));
    assert!(fixture.stderr.flushed());
    fixture.stop().await;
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
