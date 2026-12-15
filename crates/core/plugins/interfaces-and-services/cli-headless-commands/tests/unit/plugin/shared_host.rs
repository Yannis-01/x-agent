use super::*;

#[test]
fn ut_rejected_retry_is_bound_to_request_owner_and_single_use() {
    let mut rejected = Rejected::default();
    let request: HeadlessRequest = serde_json::from_value(serde_json::json!({
        "execution_mode": "shared", "prompt":"hello", "disallowed_tools":[], "replay_user_messages":false
    })).unwrap();
    let principal = RequestPrincipal::Launcher;
    let other = RequestPrincipal::Device {
        owner_id: "other".into(),
    };
    let id = SessionId::from("s-1".to_owned());
    rejected.remember(id.clone(), principal.clone(), request.clone());
    assert!(rejected.claim(Some("s-1"), &other, &request).is_err());
    assert!(
        rejected
            .claim(
                Some("s-1"),
                &principal,
                &HeadlessRequest {
                    prompt: "changed".into(),
                    ..request.clone()
                }
            )
            .is_err()
    );
    assert_eq!(
        rejected.claim(Some("s-1"), &principal, &request).unwrap(),
        Some(id)
    );
    assert!(rejected.claim(Some("s-1"), &principal, &request).is_err());
    assert_eq!(rejected.claim(None, &principal, &request).unwrap(), None);
}
