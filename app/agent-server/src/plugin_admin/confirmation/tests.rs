use super::*;
use crate::plugin_admin::Action;

fn command() -> Command {
    Command {
        action: Action::Upgrade,
        actor: "launcher".into(),
        plugin_id: "worker.text".into(),
        request_id: "request".into(),
        idempotency_key: "key".into(),
        target_version: "2.0.0".into(),
        package_sha256: "ab".repeat(32),
        expected_revision: 4,
    }
}

#[test]
fn challenge_binds_every_field_and_reserves_a_single_execution() {
    let table = Confirmations::default();
    let command = command();
    let first = table.preview(&command, None).unwrap();
    let repeated = table.preview(&command, None).unwrap();
    assert_eq!(first.token.as_str(), repeated.token.as_str());
    let digest = token_digest(&command.actor, &first.token);

    for alter in [
        |command: &mut Command| command.plugin_id = "different".into(),
        |command: &mut Command| command.actor = "device:local-user".into(),
        |command: &mut Command| command.action = Action::Rollback,
        |command: &mut Command| command.request_id = "different".into(),
        |command: &mut Command| command.target_version = "3.0.0".into(),
        |command: &mut Command| command.package_sha256 = "aa".repeat(32),
        |command: &mut Command| command.expected_revision += 1,
    ] {
        let mut altered = command.clone();
        alter(&mut altered);
        assert!(matches!(
            table.claim(&altered, digest, None),
            Err(Failure::Conflict)
        ));
    }
    assert!(matches!(
        table.claim(&command, [0; 32], None),
        Err(Failure::Conflict)
    ));
    let mut claim = table.claim(&command, digest, None).unwrap().unwrap();
    assert!(matches!(
        table.claim(&command, digest, None),
        Err(Failure::Busy)
    ));
    claim.consume();
    drop(claim);
    assert!(table.claim(&command, digest, None).unwrap().is_none());
}

#[test]
fn expired_token_cannot_reserve_an_execution() {
    let table = Confirmations::default();
    let command = command();
    let first = table.preview(&command, None).unwrap();
    table.0.lock().unwrap().get_mut("key").unwrap().expires = Instant::now();
    assert!(
        table
            .claim(&command, token_digest(&command.actor, &first.token), None)
            .unwrap()
            .is_none()
    );
    let replacement = table.preview(&command, None).unwrap();
    assert_ne!(first.token.as_str(), replacement.token.as_str());
}

#[test]
fn concurrent_commands_for_one_plugin_preserve_the_other_challenge() {
    let table = Confirmations::default();
    let first = command();
    let mut second = first.clone();
    second.request_id = "other-request".into();
    second.idempotency_key = "other-key".into();
    let first_token = table.preview(&first, None).unwrap();
    let second_token = table.preview(&second, None).unwrap();
    let mut active = table
        .claim(&first, token_digest(&first.actor, &first_token.token), None)
        .unwrap()
        .unwrap();
    let secondary_digest = token_digest(&second.actor, &second_token.token);
    assert!(matches!(
        table.claim(&second, secondary_digest, None),
        Err(Failure::Busy)
    ));
    active.consume();
    drop(active);
    assert!(
        table
            .claim(&second, secondary_digest, None)
            .unwrap()
            .is_some()
    );
}
