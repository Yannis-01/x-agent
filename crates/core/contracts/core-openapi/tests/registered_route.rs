//! Linked declarations are available to SDK export before plugin activation.
use core_openapi::{Contract, RequestType, Version, export_internal_openapi, export_openapi, v2};
use core_openapi::{RouteDeclaration, sdk_route};

const IMPORT: Contract = Contract {
    id: "probe.import",
    path: "/probe/import",
    ..v2::assets::ASSETS_FROM_OC_MIGRATE
};
const STATUS: Contract = Contract {
    id: "probe.status",
    method: "GET",
    path: "/probe/status",
    visibility: "public",
    requestType: RequestType::Void,
    ..IMPORT
};

#[allow(dead_code)]
fn registration_arguments() -> [&'static RouteDeclaration; 2] {
    [sdk_route!(V2, STATUS), sdk_route!(V2, IMPORT)]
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
    let err = core_openapi::export_openapi_with_contracts(Version::V2, [&STATUS]).unwrap_err();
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
            ..STATUS
        },
        Contract {
            path: "/{bad",
            ..STATUS
        },
        Contract {
            method: "TRACE",
            ..STATUS
        },
        Contract {
            visibility: "typo",
            ..STATUS
        },
    ] {
        assert!(RouteDeclaration(Version::V2, contract).validate().is_err());
    }
    assert!(RouteDeclaration(Version::V1, IMPORT).validate().is_err());
}

#[test]
fn public_export_detects_conflicts_with_internal_routes() {
    for contract in [
        Contract {
            id: "public.collision",
            visibility: "public",
            ..IMPORT
        },
        Contract {
            path: "/another-path",
            visibility: "public",
            ..IMPORT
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
            ..STATUS
        };
        let error =
            core_openapi::export_openapi_with_contracts(Version::V2, [&contract]).unwrap_err();
        assert!(
            error.to_string().contains(contract.id) && error.to_string().contains(expected),
            "{error}"
        );
    }
}
