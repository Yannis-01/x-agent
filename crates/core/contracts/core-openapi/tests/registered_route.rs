//! Linked declarations are available to SDK export before plugin activation.
use core_openapi::{
    Auth, Contract, Response, SdkContract, Version, export_internal_openapi, export_openapi, v2,
};
use core_openapi::{Body, RouteDeclaration, sdk_route};

const IMPORT: SdkContract = SdkContract::v2("probe.import")
    .post("/probe/import")
    .internal()
    .auth(Auth::root())
    .body(Body::required_json::<String>("ProbeInput"))
    .capability("assets", "migrate")
    .summary("Import a probe")
    .returns(Response::json::<String>(
        200,
        "ProbeResult",
        "Import result",
    ));
const STATUS: SdkContract = SdkContract::v2("probe.status")
    .get("/probe/status")
    .public()
    .auth(Auth::root())
    .tags(&["probe"])
    .summary("Check probe status")
    .returns(Response::json::<String>(200, "ProbeStatus", "Status"));

#[allow(dead_code)]
fn registration_arguments() -> [&'static RouteDeclaration; 2] {
    [sdk_route!(STATUS), sdk_route!(IMPORT)]
}

#[test]
fn export_selects_version_and_visibility_without_running_registration() {
    let public = export_openapi(Version::V2).unwrap();
    let internal = export_internal_openapi("test").unwrap();
    let get = &public["paths"][STATUS.path]["get"];
    assert_eq!(get["operationId"], STATUS.id);
    assert!(get.get("requestBody").is_none());
    let post = &internal["paths"][IMPORT.path]["post"];
    assert_eq!(post["operationId"], IMPORT.id);
    assert_eq!(
        post["x-codeagent-capability"],
        serde_json::json!({"resource": "assets", "action": "migrate"})
    );
    assert_eq!(post["requestBody"]["required"], true);
    assert!(public["paths"].get(IMPORT.path).is_none());
    assert!(internal["paths"].get(STATUS.path).is_none());
    assert!(
        export_openapi(Version::V1).unwrap()["paths"]
            .get(STATUS.path)
            .is_none()
    );
}

#[test]
fn explicit_and_discovered_operations_cannot_shadow_each_other() {
    let err =
        core_openapi::export_openapi_with_contracts(Version::V2, [&STATUS.operation]).unwrap_err();
    assert!(
        err.to_string()
            .contains("duplicate OpenAPI operation probe.status")
    );
}

#[test]
fn rejects_unsupported_route_declarations() {
    for contract in [
        Contract {
            path: "relative",
            ..STATUS.operation
        },
        Contract {
            path: "/{bad",
            ..STATUS.operation
        },
        Contract {
            method: "TRACE",
            ..STATUS.operation
        },
        Contract {
            visibility: "typo",
            ..STATUS.operation
        },
    ] {
        assert!(RouteDeclaration(Version::V2, contract).validate().is_err());
    }
    assert!(
        RouteDeclaration(Version::V1, IMPORT.operation)
            .validate()
            .is_err()
    );
}

#[test]
fn public_export_detects_conflicts_with_internal_routes() {
    for contract in [
        Contract {
            id: "public.collision",
            visibility: "public",
            ..IMPORT.operation
        },
        Contract {
            path: "/another-path",
            visibility: "public",
            ..IMPORT.operation
        },
    ] {
        let error =
            core_openapi::export_openapi_with_contracts(Version::V2, [&contract]).unwrap_err();
        assert!(error.to_string().contains(IMPORT.id), "{error}");
    }
}

#[test]
fn missing_and_extra_path_parameters_fail_export() {
    for (path, schema, expected) in [
        ("/probe/{id}", None, "missing path parameter id"),
        (
            "/probe",
            v2::session::SESSION_GET.paramsSchema,
            "unexpected path parameter sessionID",
        ),
    ] {
        let contract = Contract {
            id: "probe.parameters",
            path,
            paramsSchema: schema,
            ..STATUS.operation
        };
        let error =
            core_openapi::export_openapi_with_contracts(Version::V2, [&contract]).unwrap_err();
        assert!(
            error.to_string().contains(contract.id) && error.to_string().contains(expected),
            "{error}"
        );
    }
}

#[test]
fn versioned_builder_preserves_optional_body_and_contentless_response() {
    const PROBE: SdkContract = SdkContract::v2("probe.optional")
        .patch("/probe")
        .internal()
        .auth(Auth::scope("probe:write"))
        .body(Body::optional_json::<String>("ProbeInput"))
        .summary("Optional input")
        .returns(Response::without_schema("empty", 204, "void", "No content"));

    assert_eq!(PROBE.version, Version::V2);
    assert_eq!(PROBE.requestType.name(), "ProbeInput");
    assert_eq!(PROBE.responseType, "void");
    let doc =
        core_openapi::export_openapi_with_contracts(PROBE.version, [&PROBE.operation]).unwrap();
    let op = &doc["paths"]["/probe"]["patch"];
    assert_eq!(op["requestBody"]["required"], false);
    assert_eq!(op["x-codeagent-visibility"], "internal");
    assert_eq!(op["x-codeagent-auth-scope"], "probe:write");
    assert_eq!(
        op["x-codeagent-capability"],
        serde_json::json!({"resource": "probe", "action": "optional"})
    );
    assert_eq!(
        op["responses"]["204"],
        serde_json::json!({"description": "No content"})
    );
}
