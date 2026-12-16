use axum::http::StatusCode;

use crate::{browser_auth, browser_socket, notifications};

#[test]
fn protocol_paths_are_declared() {
    for path in [
        browser_auth::ISSUE_PATH,
        browser_auth::REDEEM_PATH,
        browser_socket::SOCKET_PATH,
        browser_socket::TICKET_PATH,
        notifications::LIST_PATH,
        notifications::ACKNOWLEDGE_PATH,
    ] {
        assert!(!path.is_empty());
    }
    assert!(!browser_socket::PROTOCOL.is_empty());
}

#[test]
fn native_required_is_callable() {
    assert_eq!(
        browser_auth::native_required().status(),
        StatusCode::FORBIDDEN
    );
}
