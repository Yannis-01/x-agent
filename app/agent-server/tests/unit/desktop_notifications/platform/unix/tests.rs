use super::*;

#[test]
fn refuses_remote_and_command_based_session_buses() {
    assert_eq!(
        local_bus(None, Some("/run/user/42")).as_deref(),
        Some("unix:path=/run/user/42/bus")
    );
    assert_eq!(
        local_bus(Some("unix:abstract=/tmp/session"), None).as_deref(),
        Some("unix:abstract=/tmp/session")
    );
    for value in [
        "tcp:host=127.0.0.1",
        "unixexec:path=/bin/program",
        "unix:path=/tmp/bus;tcp:host=remote",
        "unix:path=relative",
        "unix:path=/tmp/bus,unexpected=value",
    ] {
        assert!(local_bus(Some(value), Some("/run/user/42")).is_none());
    }
}
