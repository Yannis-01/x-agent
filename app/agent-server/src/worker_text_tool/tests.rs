use super::*;

#[test]
fn rpc_mode_participates_in_the_deployed_worker_fingerprint() {
    let package = [7; 32];
    assert_eq!(tool_fingerprint(package, false), package);
    assert_ne!(tool_fingerprint(package, true), package);
    assert_ne!(
        tool_fingerprint(package, true),
        tool_fingerprint([8; 32], true)
    );
}
