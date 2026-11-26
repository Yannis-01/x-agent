use super::*;

#[test]
fn seatbelt_grants_only_the_literal_ipc_endpoint() {
    assert!(PROFILE.contains("(deny default)"));
    assert!(PROFILE.contains("(deny process-fork)"));
    assert!(PROFILE.contains("(remote unix-socket (path-literal (param \"CODEAGENT_SOCKET\")))"));
    assert!(!PROFILE.contains("(allow network*)"));
    assert!(!PROFILE.contains("(allow file-write*)"));
}
