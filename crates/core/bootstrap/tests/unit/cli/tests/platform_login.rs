use super::*;
use core_contracts::platform_login::{LoginSession, PlatformAccount, PlatformAccountKey};
use std::future::ready;

/// UT for interruption after a durable login wins.
/// # Brief
/// Observe the authenticated result returned by cancellation and retain it for CLI presentation.
#[tokio::test]
async fn ut_interrupt_preserves_the_completed_login() {
    let session = LoginSession {
        account: PlatformAccount {
            key: PlatformAccountKey {
                provider_id: "fixture".into(),
                authority: "https://login.example.invalid".into(),
                domain: "fixture-domain".into(),
                subject: "committed-subject".into(),
            },
            display_name: None,
            avatar_url: None,
            email: None,
        },
        expires_at: 4_000_000_000,
        login_version: 1,
        credential_version: 1,
    };
    let result = resolve_interrupted(ready(Ok(LoginProgress::Authenticated(session)))).await;
    let LoginProgress::Authenticated(completed) = result else {
        panic!("interrupted CLI discarded the completed login");
    };
    assert_eq!(completed.account.key.subject, "committed-subject");
    assert_eq!(completed.login_version, 1);
}
