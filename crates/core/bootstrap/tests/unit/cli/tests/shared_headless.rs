use super::*;

/// UT: Explicit endpoints cannot redirect credentials away from loopback.
#[test]
fn ut_explicit_endpoint_accepts_only_a_concrete_loopback_origin() {
    assert_eq!(
        explicit_endpoint("http://127.0.0.1:8765").unwrap(),
        "127.0.0.1:8765".parse().unwrap()
    );
    assert!(explicit_endpoint("http://[::1]:8765/").is_ok());
    for address in [
        "https://127.0.0.1:8765",
        "http://192.0.2.1:8765",
        "http://127.0.0.1:0",
        "http://127.0.0.1:8765/session",
        "http://127.0.0.1:8765/?token=x",
        "http://user@127.0.0.1:8765",
        "http://localhost:8765",
    ] {
        assert!(explicit_endpoint(address).is_err(), "{address}");
    }
}
