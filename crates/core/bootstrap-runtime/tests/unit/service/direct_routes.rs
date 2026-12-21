use super::sdk_host_routes;
use axum::http::Method;
use codeagent_plugin_updates_and_operations::shared_host::routes;

#[test]
fn sdk_inventory_follows_listener_configuration() {
    let web_start = routes::web_start().unwrap();
    for (sdk_ready, resident) in [(false, false), (false, true), (true, false), (true, true)] {
        let (_, mut inventory) = sdk_host_routes(sdk_ready, resident, "http://127.0.0.1:8765")
            .unwrap()
            .into_parts();
        inventory.extend(super::stop_control::declarations(sdk_ready).into_parts().1);
        for (method, path, expected) in [
            (Method::POST, "/api/v1/server/shutdown", sdk_ready),
            (Method::GET, routes::STATUS, true),
            (Method::HEAD, routes::STATUS, true),
            (Method::POST, routes::HANDSHAKE, true),
            (Method::POST, routes::STOP, true),
            (Method::POST, web_start.as_str(), resident),
            (
                Method::GET,
                core_bootstrap_transport::web_client::PAGE,
                resident,
            ),
            (
                Method::GET,
                core_bootstrap_transport::web_client::SCRIPT,
                resident,
            ),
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

#[test]
fn memory_workspace_routes_are_declared_in_normal_and_maintenance_modes() {
    for maintenance in [false, true] {
        let routes = super::declared_http_routes(maintenance);
        for method in [Method::GET, Method::DELETE] {
            assert!(
                routes.iter().any(|route| {
                    route.path == "/api/v2/memory/files"
                        && route.method == method
                        && route.plugin_id == "memory_management"
                }),
                "missing memory files {method} declaration in maintenance={maintenance}"
            );
        }
    }
}
