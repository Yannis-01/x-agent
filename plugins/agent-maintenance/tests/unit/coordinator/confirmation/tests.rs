use super::*;

#[test]
fn clearing_a_generation_discards_all_pending_confirmations() {
    let confirmations = Confirmations::default();
    let command = Command {
        request_id: "r".into(),
        idempotency_key: "i".into(),
        expected_revision: 0,
        confirmation_token: None,
    };
    let (token, _) = confirmations.prepare(Action::Enter, &command).unwrap();
    let digest = hex::encode(Sha256::digest(token));
    assert!(
        confirmations
            .verify(Action::Enter, &command, &digest)
            .is_ok()
    );
    confirmations.clear();
    assert!(matches!(
        confirmations.verify(Action::Enter, &command, &digest),
        Err(Failure::Conflict)
    ));
}
