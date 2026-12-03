use super::*;

#[test]
fn failed_poll_preserves_the_last_provider_interval() {
    let mut attempts = Attempts::default();
    let (id, _owner) = attempts
        .start(AttemptBinding {
            scope: LoginScope::global(),
            owner: LoginCaller::new("fixture").unwrap(),
            generation: 1,
            epoch: 0,
            login_version: 0,
        })
        .unwrap();
    let attempt = attempts.live(&id).unwrap();
    attempt
        .waiting(
            id,
            LoginSecret::new("attempt".into()).unwrap(),
            LoginInteraction {
                verification_url: "https://example.test/verify".into(),
                user_code: None,
                expires_in: Duration::from_secs(120),
                poll_interval: Duration::from_secs(2),
            },
        )
        .unwrap();

    for seconds in [2, 47] {
        if seconds == 47 {
            attempt
                .waiting_again(id, Duration::from_secs(seconds))
                .unwrap();
        }
        let Phase::Waiting(waiting) = &mut attempt.phase else {
            panic!("expected pending attempt")
        };
        waiting.next_poll = Instant::now();
        let claim = attempt.poll(id).unwrap();
        assert!(matches!(&claim, PollClaim::Remote(_)));
        drop(claim); // The provider call failed before returning any new interval.
        let PollClaim::Local(LoginProgress::AwaitingUser { interaction, .. }) =
            attempt.poll(id).unwrap()
        else {
            panic!("an immediate retry reached the provider");
        };
        assert!(interaction.poll_interval > Duration::from_secs(seconds - 1));
    }
}
