use super::sdk_host_routes;
use axum::http::Method;

#[test]
fn sdk_inventory_follows_listener_configuration() {
    for (sdk_ready, resident) in [(false, false), (false, true), (true, false), (true, true)] {
        let (_, inventory) = sdk_host_routes(sdk_ready, resident).into_parts();
        for (method, path, expected) in [
            (Method::POST, "/api/v1/server/shutdown", sdk_ready),
            (Method::GET, "/api/v1/global/health", sdk_ready || resident),
            (Method::HEAD, "/api/v1/global/health", sdk_ready || resident),
            (Method::GET, "/api/v2/global/health", sdk_ready || resident),
            (Method::HEAD, "/api/v2/global/health", sdk_ready || resident),
        ] {
            assert_eq!(
                inventory.contains(&(method.clone(), path.into())),
                expected,
                "sdk_ready={sdk_ready}, resident={resident}, {method} {path}"
            );
        }
    }
}
