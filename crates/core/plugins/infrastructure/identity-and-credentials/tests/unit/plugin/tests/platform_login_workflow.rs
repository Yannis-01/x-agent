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

fn interaction() -> (
    LoginInteraction,
    watch::Sender<bool>,
    mpsc::Receiver<PlatformLoginPrompt>,
    watch::Sender<()>,
) {
    let (signal, interrupted) = watch::channel(false);
    let (progress, prompts) = mpsc::channel(1);
    let (waiting, abandoned) = watch::channel(());
    (
        LoginInteraction {
            progress,
            interrupted,
            abandoned,
        },
        signal,
        prompts,
        waiting,
    )
}

/// UT for backpressure and acknowledgment on the bounded progress channel.
/// # Brief
/// Fill the channel before starting the login prompt. Resume progress by reading
/// the queued item, and verify the workflow waits for confirmation of display.
#[tokio::test]
async fn ut_full_progress_channel_waits_for_the_receiver() {
    let (mut interaction, _signal, mut prompts, _waiting) = interaction();
    let (displayed, _previous_confirmation) = oneshot::channel();
    interaction
        .progress
        .try_send(PlatformLoginPrompt {
            verification_url: "https://login.example.invalid/first".into(),
            user_code: None,
            displayed,
        })
        .unwrap();
    let send = interaction.request_prompt_display(
        "https://login.example.invalid/next".into(),
        Some("MATCH".into()),
    );
    tokio::pin!(send);
    tokio::select! {
        biased;
        sent = &mut send => panic!("login settled while its progress channel was full: {sent}"),
        _ = tokio::task::yield_now() => {},
    }
    assert_eq!(
        prompts.recv().await.unwrap().verification_url,
        "https://login.example.invalid/first"
    );
    let prompt = tokio::select! {
        biased;
        sent = &mut send => panic!("login continued without confirmation: {sent}"),
        prompt = prompts.recv() => prompt.unwrap(),
    };
    assert_eq!(prompt.user_code.as_deref(), Some("MATCH"));
    tokio::select! {
        biased;
        sent = &mut send => panic!("delivery alone acknowledged the prompt: {sent}"),
        _ = tokio::task::yield_now() => {},
    }
    prompt.displayed.send(()).unwrap();
    assert!(send.await);
}

/// UT for interruption after a durable login wins.
/// # Brief
/// Observe the authenticated result returned by cancellation and retain it for presentation.
#[tokio::test]
async fn ut_interrupt_preserves_the_completed_login() {
    let PlatformLoginOutcome::Authenticated(completed) =
        resolve_interrupted(ready(Ok(completed_login()))).await
    else {
        panic!("interruption discarded the completed login");
    };
    assert_eq!(completed.account.key.subject, "committed-subject");
    assert_eq!(completed.login_version, 1);
}

/// UT for interruption while the initial authorization is committing independently.
/// # Brief
/// Interrupt after the blocking worker starts, then observe the committed account.
#[tokio::test]
async fn ut_begin_interrupt_preserves_the_result_of_an_in_flight_commit() {
    let (mut interaction, signal, _prompts, _waiting) = interaction();
    let mut worker_started = interaction.interrupted.clone();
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
            &mut interaction
        ),
        async {
            worker_started.wait_for(|flag| *flag).await.unwrap();
            release.send(()).unwrap();
        },
    );
    let Some(LoginProgress::Authenticated(session)) = result.unwrap() else {
        panic!("completed initial login was discarded");
    };
    assert_eq!(session.account.key.subject, "committed-subject");
}

/// UT for cancellation before the initial authorization starts.
/// # Brief
/// Deliver interruption before dispatch and verify the begin future is never polled.
#[tokio::test]
async fn ut_begin_interrupt_skips_an_unstarted_request() {
    let (mut interaction, signal, _prompts, _waiting) = interaction();
    signal.send_replace(true);
    let progress = begin_with_interrupt(
        async { panic!("begin started after cancellation") },
        |_| async { panic!("no pending attempt to cancel") },
        &mut interaction,
    )
    .await
    .unwrap();
    assert!(matches!(
        progress,
        Some(LoginProgress::Terminal(LoginTerminal::Cancelled))
    ));
}

/// UT for an unresolved initial operation after interruption.
/// # Brief
/// Leave the received operation pending and observe the unknown outcome after the grace period.
#[tokio::test]
async fn ut_begin_interrupt_does_not_claim_an_unresolved_login_was_cancelled() {
    let (mut interaction, signal, _prompts, _waiting) = interaction();
    let begin = async move {
        signal.send_replace(true);
        std::future::pending().await
    };
    let result = begin_with_interrupt(
        begin,
        |_| async { panic!("no attempt was returned") },
        &mut interaction,
    )
    .await
    .unwrap();
    assert!(result.is_none());
}

/// UT for an unresolved confirmation after interrupting a pending attempt.
/// # Brief
/// Leave Cancel stalled so the workflow cannot distinguish a winning commit from a cancellation.
#[tokio::test]
async fn ut_cancel_interrupt_reports_an_unknown_outcome_after_the_grace() {
    assert!(matches!(
        resolve_interrupted(std::future::pending()).await,
        PlatformLoginOutcome::UnknownAfterInterrupt
    ));
}
