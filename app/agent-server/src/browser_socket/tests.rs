use super::*;

#[test]
fn tickets_are_bounded_and_expire_at_the_deadline() {
    let tickets = BrowserTickets::default();
    let mut allocated = Vec::new();
    for _ in 0..MAX_PENDING_TICKETS {
        allocated.push(
            tickets
                .issue("session".into(), "device-digest".into())
                .unwrap(),
        );
    }
    assert_eq!(
        tickets.issue("session".into(), "device-digest".into()),
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    let deadline = tickets
        .0
        .lock()
        .unwrap()
        .get(&token_digest(&allocated[0]))
        .unwrap()
        .expires;
    assert!(
        tickets
            .consume("session", &allocated[0], deadline)
            .is_none()
    );
    assert!(
        tickets
            .issue("session".into(), "device-digest".into())
            .is_ok()
    );
}
