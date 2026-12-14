use super::*;

#[test]
fn requires_explicit_http_and_preserves_fixed_destination_validation() {
    assert!(parse_gateway_uri("http://gateway.test:8080/v1", false).is_none());
    assert!(parse_gateway_uri("http://gateway.test:8080/v1", true).is_some());
    assert!(parse_gateway_uri("https://[::1]:8443/v1", false).is_some());
    for address in [
        "ftp://gateway.test/v1",
        "/v1",
        "http://user@gateway.test/v1",
        "http://gateway.test:0/v1",
        "http://gateway.test:65536/v1",
        "http://gateway.test:invalid/v1",
        "http://gateway.test/v1?credential=fixture",
        "http://gateway.test/v1#fragment",
    ] {
        assert!(parse_gateway_uri(address, true).is_none(), "{address}");
    }
}
