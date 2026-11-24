use super::*;

#[test]
fn replay_identity_accepts_registered_device_id_lengths() {
    let digest = "a".repeat(64);
    let registered_device = "d".repeat(512);
    assert!(ReplayIdentity::new("key", &digest, "local-user", Some(&registered_device)).is_ok());
    let oversized = format!("{registered_device}d");
    assert!(ReplayIdentity::new("key", &digest, "local-user", Some(&oversized)).is_err());
}
