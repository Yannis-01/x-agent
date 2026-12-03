use super::*;
use identity_and_credentials_contracts::platform_login::{
    LoginSession, PlatformAccount, PlatformAccountKey,
};
use std::future::ready;

fn completed_login() -> LoginProgress {
    LoginProgress::Authenticated(LoginSession {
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
    })
}

/// UT for interruption after a durable login wins.
/// # Brief
/// Observe the authenticated result returned by cancellation and retain it for CLI presentation.
#[tokio::test]
async fn ut_interrupt_preserves_the_completed_login() {
    let result = resolve_interrupted(ready(Ok(completed_login())))
        .await
        .unwrap();
    let LoginProgress::Authenticated(completed) = result else {
        panic!("interrupted CLI discarded the completed login");
    };
    assert_eq!(completed.account.key.subject, "committed-subject");
    assert_eq!(completed.login_version, 1);
}

/// UT for interruption while the initial authorization is committing independently.
/// # Brief
/// Interrupt after the blocking worker has started. Release its successful
/// result and verify the CLI retains the committed account.
#[tokio::test]
async fn ut_begin_interrupt_preserves_the_result_of_an_in_flight_commit() {
    let (signal, mut interrupted) = watch::channel(false);
    let mut worker_started = interrupted.clone();
    let (release, blocked) = std::sync::mpsc::channel();
    let begin = async move {
        tokio::task::spawn_blocking(move || {
            signal.send_replace(true);
            blocked.recv().unwrap();
            Ok(completed_login())
        })
        .await
        .unwrap()
    };
    let (result, ()) = tokio::join!(
        begin_with_interrupt(
            begin,
            |_| async { panic!("no pending attempt to cancel") },
            &mut interrupted
        ),
        async {
            worker_started.wait_for(|flag| *flag).await.unwrap();
            release.send(()).unwrap();
        },
    );
    let LoginProgress::Authenticated(session) = result.unwrap() else {
        panic!("completed initial login was discarded");
    };
    assert_eq!(session.account.key.subject, "committed-subject");
}

/// UT for cancellation before the initial authorization starts.
/// # Brief
/// Deliver the interruption before dispatch and verify the begin future is never polled.
#[tokio::test]
async fn ut_begin_interrupt_skips_an_unstarted_request() {
    let (_signal, mut interrupted) = watch::channel(true);
    let progress = begin_with_interrupt(
        async { panic!("begin started after cancellation") },
        |_| async { panic!("no pending attempt to cancel") },
        &mut interrupted,
    )
    .await
    .unwrap();
    assert!(matches!(
        progress,
        LoginProgress::Terminal(LoginTerminal::Cancelled)
    ));
}

/// UT for an unresolved initial operation after interruption.
/// # Brief
/// Leave the received operation pending and verify the CLI reports the
/// uncertainty when the interruption budget expires.
#[tokio::test]
async fn ut_begin_interrupt_does_not_claim_an_unresolved_login_was_cancelled() {
    let (signal, mut interrupted) = watch::channel(false);
    let begin = async move {
        signal.send_replace(true);
        let result = std::future::pending().await;
        drop(signal);
        result
    };
    let result = begin_with_interrupt(
        begin,
        |_| async { panic!("no attempt was returned") },
        &mut interrupted,
    )
    .await;
    let Err(error) = result else {
        panic!("unresolved operation was reported as a known outcome");
    };
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(
        error.to_string(),
        "platform login outcome is unknown. Check auth status."
    );
}

/// UT for an unresolved confirmation after interrupting a pending attempt.
///
/// # Brief
/// Leave Cancel stalled so the CLI cannot distinguish a winning commit from a cancellation.
#[tokio::test]
async fn ut_cancel_interrupt_reports_an_unknown_outcome_after_the_grace() {
    let answer = resolve_interrupted(std::future::pending()).await;
    let Err(error) = answer else {
        panic!("unconfirmed cancellation was reported as a known outcome");
    };
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    assert_eq!(
        error.to_string(),
        "platform login outcome is unknown. Check auth status."
    );
}
