use super::*;
use cordis_plugin_sdk::{InjectSpec, Listener, ListenerOptions, Runtime};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn account_notifications_follow_binding_diffs_and_active_fallback_only() {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let host = runtime.context();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let capture = seen.clone();
    let _plugin = host
        .inject(
            "test.account-events",
            InjectSpec::none(),
            move |ctx: PluginRunContext| {
                macro_rules! record {
                    ($ty:ty, $name:literal) => {{
                        let capture = capture.clone();
                        ctx.on(Listener::<$ty>::sync(move |_, event| {
                            let p = &event.properties;
                            assert_eq!(p.provider_id, "provider");
                            capture.lock().unwrap().push((
                                $name,
                                p.account_id.clone(),
                                p.auth_version,
                            ));
                            Ok(())
                        })
                        .options(ListenerOptions::global()))
                            .unwrap();
                    }};
                }
                record!(ProviderAccountAddedEvent, "added");
                record!(ProviderAccountRemovedEvent, "removed");
                record!(ProviderAccountSwitchedEvent, "switched");
                let first = ProviderAccounts {
                    bindings: [("a".into(), Some(1)), ("b".into(), None)].into(),
                    active: Some("a".into()),
                };
                let second = ProviderAccounts {
                    bindings: [("b".into(), Some(2)), ("c".into(), None)].into(),
                    active: Some("b".into()),
                };
                accounts_published(&ctx, "provider", &first, &second);
                accounts_published(&ctx, "provider", &second, &second);
                async { Ok::<_, std::io::Error>(()) }
            },
        )
        .await
        .unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [
            ("added", "c".into(), None),
            ("removed", "a".into(), Some(1)),
            ("switched", "b".into(), Some(2))
        ]
    );
}
