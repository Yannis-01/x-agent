use core_openapi::{Auth, Capability, Contract, Response, Version, export_openapi, v1, v2};
use core_wire::{
    events::event::Event,
    requests::prompt::{SessionPromptAsyncBody, SessionPromptStatusPath, SessionPromptStatusQuery},
    responses::prompt::SessionPromptStatusResponse200,
};
use extension_management_contracts::responses::mcp::{
    McpConnectResponse200V1, McpConnectResponse200V2,
};
use std::any::type_name;

/// 队列管理只在 v2 注册，原版本的压缩执行接口均保留。
#[test]
fn queue_routes_are_scoped_to_v2() {
    let queue = "/session/{sessionID}/queue";
    for (method, path, status, scope) in [
        ("POST", queue, 202, "sessions:write"),
        ("GET", queue, 200, "sessions:read"),
        (
            "DELETE",
            "/session/{sessionID}/queue/{id}",
            200,
            "sessions:write",
        ),
    ] {
        let operation = Version::V2
            .contracts()
            .find(|c| c.method == method && c.path == path)
            .unwrap();
        assert_eq!(operation.response.status, status);
        assert_eq!(operation.auth.scope, Some(scope));
        assert!(!Version::V1.contracts().any(|c| c.path == path));
    }
}

#[test]
fn queue_removal_path_parameters_keep_plain_string_schemas() {
    let document = export_openapi(Version::V2).unwrap();
    let parameters = document["paths"]["/session/{sessionID}/queue/{id}"]["delete"]["parameters"]
        .as_array()
        .unwrap();
    assert_eq!(parameters.len(), 2);
    for name in ["sessionID", "id"] {
        let parameter = parameters
            .iter()
            .find(|parameter| parameter["name"] == name)
            .unwrap();
        assert_eq!(parameter["in"], "path");
        assert_eq!(parameter["required"], true);
        assert_eq!(parameter["schema"], serde_json::json!({"type": "string"}));
    }
}

#[test]
fn prompt_status_matches_the_typescript_contract_fields() {
    for contract in [
        v1::prompt::SESSION_PROMPT_STATUS,
        v2::prompt::SESSION_PROMPT_STATUS,
    ] {
        let Contract {
            id,
            visibility,
            clientMethod: client_method,
            requestType: request_type,
            responseType: response_type,
            method,
            path,
            tags,
            summary,
            description: operation_description,
            auth: Auth { kind, scope },
            paramsSchema: params,
            querySchema: query,
            response:
                Response {
                    kind: response_kind,
                    status,
                    description,
                    schema,
                },
            capability: Capability { resource, action },
        } = contract.operation;
        assert_eq!(id, "session.prompt_status");
        assert_eq!(visibility, "public");
        assert_eq!(client_method, Some("getPromptStatus"));
        assert_eq!(
            (request_type.name(), response_type),
            ("void", "PromptStatusResponse")
        );
        assert_eq!(method, "GET");
        assert_eq!(path, "/session/{sessionID}/prompt/{promptID}/status");
        assert_eq!(tags, &["prompt"]);
        assert_eq!(summary, "查询单次 prompt 状态");
        assert_eq!(operation_description, None);
        assert_eq!((kind, scope), ("scope", Some("sessions:read")));
        assert_eq!(
            (response_kind, status, description),
            ("json", 200, "prompt 运行状态")
        );
        assert_eq!((resource, action), ("session", "prompt_status"));
        assert_eq!(
            params.unwrap().rust_type_name(),
            type_name::<SessionPromptStatusPath>()
        );
        assert_eq!(
            query.unwrap().rust_type_name(),
            type_name::<SessionPromptStatusQuery>()
        );
        assert_eq!(
            schema.unwrap().rust_type_name(),
            type_name::<SessionPromptStatusResponse200>()
        );
    }
}

#[test]
fn retired_prompt_operations_are_only_exported_in_v2() {
    for operation in ["session.prompt_async", "session.abort"] {
        assert!(
            !Version::V1
                .contracts()
                .any(|contract| contract.id == operation)
        );
        assert!(
            Version::V2
                .contracts()
                .any(|contract| contract.id == operation)
        );
    }
}

#[test]
fn request_body_and_event_still_reference_wire_types() {
    let prompt = v2::prompt::SESSION_PROMPT_ASYNC;
    assert_eq!(prompt.requestType.name(), "PromptAsyncRequest");
    let body = Version::V2.request_body(prompt.id).unwrap();
    assert!(body.required);
    assert_eq!(
        body.schema.rust_type_name(),
        type_name::<SessionPromptAsyncBody>()
    );

    let event = v2::event::EVENT_SUBSCRIBE;
    assert_eq!(event.response.kind, "sse");
    assert_eq!(
        event.response.schema.unwrap().rust_type_name(),
        type_name::<Event>()
    );
}

#[test]
fn versioned_responses_keep_the_correct_type_and_schema() {
    let v1 = v1::mcp::MCP_CONNECT.response.schema.unwrap();
    let v2 = v2::mcp::MCP_CONNECT.response.schema.unwrap();
    assert_eq!(v1.rust_type_name(), type_name::<McpConnectResponse200V1>());
    assert_eq!(v2.rust_type_name(), type_name::<McpConnectResponse200V2>());
    let v1_document = export_openapi(Version::V1).unwrap();
    let v2_document = export_openapi(Version::V2).unwrap();
    let path = v1::mcp::MCP_CONNECT.path;
    let schema = |document: &serde_json::Value| {
        document["paths"][path]["post"]["responses"]["200"]["content"]["application/json"]["schema"]
            .clone()
    };
    assert_ne!(schema(&v1_document), schema(&v2_document));
}

#[test]
fn exporter_includes_operations_components_and_extensions() {
    for (version, operation_count) in [(Version::V1, 58), (Version::V2, 93)] {
        let document = export_openapi(version).unwrap();
        assert_eq!(document["openapi"], "3.1.0");
        assert_eq!(
            version
                .contracts()
                .filter(|c| c.visibility == "public")
                .count(),
            operation_count
        );
        let mcp = &document["paths"][v1::mcp::MCP_CONNECT.path]["post"];
        assert_eq!(mcp["operationId"], "mcp.connect");
        assert!(mcp["responses"]["200"]["content"]["application/json"]["schema"].is_object());
        let global_event = &document["paths"]["/global/event"]["get"];
        let global_description = global_event["description"].as_str().unwrap();
        assert!(global_description.contains("{directory,payload}"));
        assert!(global_description.contains("without SSE id or checkpoint frames"));
        assert!(!global_description.contains("journal-v1"));

        let event = &document["paths"]["/event"]["get"];
        assert_eq!(event["x-codeagent-response-kind"], "sse");
        assert_eq!(
            event["responses"]["200"]["content"]["text/event-stream"]["schema"]["$ref"],
            "#/components/schemas/Event"
        );
        let schemas = &document["components"]["schemas"];
        assert!(
            schemas["Event"]["oneOf"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!({
                    "$ref": "#/components/schemas/EventCatalogUpdated"
                }))
        );
        assert_eq!(
            schemas["EventCatalogUpdated"]["properties"]["type"]["const"],
            "CatalogUpdated"
        );
        assert_eq!(
            schemas["EventCatalogUpdated"]["properties"]["properties"]["additionalProperties"],
            false
        );
        let parameters = event["parameters"].as_array().unwrap();
        assert!(parameters.iter().any(|parameter| parameter["name"] == "workspace" && parameter["required"] == false));
        assert!(
            parameters
                .iter()
                .any(|parameter| parameter["name"] == "cursor")
        );
        assert!(parameters.iter().any(|parameter| parameter["name"] == "directory" && parameter["required"] == false));
        assert!(document["paths"].get("/event/snapshot").is_none());
        for schema in [
            "EventSnapshot",
            "EventSnapshotQuery",
            "EventSnapshotState",
            "EventSnapshotSession",
            "EventSnapshotSessionTime",
        ] {
            assert!(
                document["components"]["schemas"].get(schema).is_none(),
                "retired schema: {schema}"
            );
        }
        assert!(
            document["components"]["schemas"]["GlobalEvent"]["required"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("directory"))
        );
    }
}

#[test]
fn additional_declarations_export_derived_schemas_offline() {
    use core_openapi::{Schema, export_openapi_with_contracts};

    #[derive(schemars::JsonSchema)]
    struct ExportPath {
        #[allow(dead_code)]
        id: String,
    }

    let contract = Contract {
        id: "example.offline",
        path: "/example/{id}",
        paramsSchema: Some(Schema::derived::<ExportPath>()),
        querySchema: None,
        responseType: "String",
        response: Response {
            kind: "json",
            status: 200,
            description: "Example result",
            schema: Some(Schema::derived::<String>()),
        },
        ..v2::prompt::SESSION_PROMPT_STATUS.operation
    };
    let document = export_openapi_with_contracts(Version::V2, [&contract]).unwrap();
    let operation = &document["paths"][contract.path]["get"];
    assert_eq!(operation["operationId"], contract.id);
    assert_eq!(operation["parameters"][0]["name"], "id");
    assert_eq!(operation["parameters"][0]["required"], true);
    assert_eq!(
        operation["responses"]["200"]["content"]["application/json"]["schema"]["type"],
        "string"
    );
}

#[test]
fn wire_contract_preserves_nullability_and_nested_constraints() {
    let document = export_openapi(Version::V2).unwrap();
    let components = &document["components"]["schemas"];
    let auth = &components["AuthStatusResult"];
    assert!(
        auth["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "provider")
    );
    assert_eq!(
        auth["properties"]["provider"]["anyOf"],
        serde_json::json!([
            {"$ref": "#/components/schemas/AuthProviderType"}, {"type": "null"}
        ])
    );
    let commands = &components["PreemptCancelRequest"]["properties"]["commandUuids"];
    assert_eq!(commands["minItems"], 1);
    assert_eq!(commands["items"]["minLength"], 1);
    let parameters = document["paths"]["/config/providers"]["get"]["parameters"]
        .as_array()
        .unwrap();
    let refresh = parameters.iter().find(|p| p["name"] == "refresh").unwrap();
    assert_eq!(refresh["schema"]["type"], "boolean");
    assert_eq!(refresh["required"], false);
}

#[test]
fn published_contract_preserves_parameter_order_and_component_ids() {
    for version in [Version::V1, Version::V2] {
        let document = export_openapi(version).unwrap();
        let parameters = document["paths"]["/config/providers"]["get"]["parameters"]
            .as_array()
            .unwrap();
        let names: Vec<_> = parameters
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["directory", "workspace", "refresh"]);
        let config = &document["components"]["schemas"]["ConfigInfo"];
        assert_eq!(config["$id"], "#/components/schemas/ConfigInfo");
        assert_eq!(
            config["properties"]["server"]["properties"]["port"]["maximum"],
            9_007_199_254_740_991_i64
        );
    }
}

#[test]
fn default_export_excludes_internal_contracts_and_preserves_explicit_additions() {
    use std::collections::HashSet;
    let catalog: Vec<_> = Version::V2
        .contracts()
        .filter(|c| c.visibility == "internal")
        .collect();
    assert_eq!(catalog.len(), 100);
    let mut ids = HashSet::new();
    let mut routes = HashSet::new();
    for contract in &catalog {
        assert_eq!(contract.visibility, "internal");
        assert!(ids.insert(contract.id));
        assert!(routes.insert((contract.method, contract.path)));
    }
    for version in [Version::V1, Version::V2] {
        let public = export_openapi(version).unwrap();
        assert_eq!(
            version
                .contracts()
                .filter(|c| c.visibility == "internal")
                .count(),
            if version == Version::V2 { 100 } else { 0 }
        );
        assert!(
            public["paths"]
                .as_object()
                .unwrap()
                .values()
                .all(|methods| methods
                    .as_object()
                    .unwrap()
                    .values()
                    .all(|op| op["x-codeagent-visibility"] == "public"))
        );
        let custom = Contract {
            id: "custom.internal",
            path: "/custom/internal",
            ..*catalog[0]
        };
        let combined = core_openapi::export_openapi_with_contracts(version, [&custom]).unwrap();
        assert_eq!(
            combined["paths"][custom.path][custom.method.to_ascii_lowercase()]["operationId"],
            custom.id
        );
    }
}

#[test]
fn internal_export_preserves_inline_constraints_and_named_responses() {
    let document = core_openapi::export_internal_openapi("fixture-build").unwrap();
    assert_eq!(document["info"]["version"], "fixture-build");
    let paths = document["paths"].as_object().unwrap();
    assert_eq!(paths.len(), 94);
    assert!(
        paths
            .values()
            .flat_map(|methods| methods.as_object().unwrap().values())
            .all(|op| op["x-codeagent-visibility"] == "internal")
    );
    let schemas = &document["components"]["schemas"];
    assert_eq!(schemas.as_object().unwrap().len(), 358);
    assert_eq!(
        schemas["SubagentRecoveryRequest"]["properties"]["agentIds"]["items"]["minLength"].as_u64(),
        Some(1)
    );
    assert_eq!(
        paths["/session/{sessionID}/activate"]["post"]["responses"]["200"]["content"]["application/json"]
            ["schema"]["$ref"],
        "#/components/schemas/BooleanResponse"
    );
    let events = &schemas["HookListResponse"]["properties"]["events"];
    assert!(
        events["required"]
            .as_array()
            .is_some_and(|names| !names.is_empty())
    );
    assert_eq!(events["required"], events["propertyNames"]["enum"]);
}

#[test]
fn v1_model_list_is_published_with_the_existing_catalog_contract() {
    let doc = export_openapi(Version::V1).unwrap();
    let list = &doc["paths"]["/models"]["get"];
    let catalog = &doc["paths"]["/config/providers"]["get"];
    assert_eq!(list["operationId"], "models.list");
    assert_eq!(list["x-codeagent-client-method"], "list");
    assert_eq!(list["x-codeagent-visibility"], "public");
    assert_eq!(list["security"], catalog["security"]);
    assert_eq!(list["parameters"], catalog["parameters"]);
    assert_eq!(
        list["responses"]["200"]["content"],
        catalog["responses"]["200"]["content"]
    );
}

#[test]
fn only_v2_session_update_supports_nullable_model_without_changing_other_fields() {
    let v1 = export_openapi(Version::V1).unwrap();
    let v2 = export_openapi(Version::V2).unwrap();
    let patch = &v2["paths"]["/session/{sessionID}"]["patch"]["requestBody"];
    assert_eq!(
        patch["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/SessionUpdateRequestV2"
    );
    let schema = &v2["components"]["schemas"]["SessionUpdateRequestV2"];
    assert_eq!(schema["dependentSchemas"]["model"]["maxProperties"], 1);
    assert_eq!(schema["additionalProperties"], false);
    assert!(schema.get("required").is_none());
    let mut fields = schema["properties"].clone();
    let target = fields.as_object_mut().unwrap().remove("model").unwrap();
    assert_eq!(
        fields,
        v1["components"]["schemas"]["SessionUpdateRequest"]["properties"]
    );
    assert_eq!(target["type"], serde_json::json!(["object", "null"]));
    assert_eq!(target["required"], serde_json::json!(["providerID", "id"]));
    assert_eq!(target["additionalProperties"], false);
}

#[test]
fn v2_session_model_selection_preserves_shared_query_contracts() {
    let v1 = export_openapi(Version::V1).unwrap();
    let v2 = export_openapi(Version::V2).unwrap();
    for (path, method) in [("/session", "post"), ("/session/{sessionID}", "patch")] {
        assert_eq!(
            v2["paths"][path][method]["parameters"],
            v1["paths"][path][method]["parameters"]
        );
    }
}

#[test]
fn session_abort_response_schema_is_not_self_referential() {
    let document = export_openapi(Version::V2).unwrap();
    let schema = &document["components"]["schemas"]["SessionAbortResponse"];
    assert_eq!(schema["type"], "object");
    assert!(schema.get("$ref").is_none());

    let response_schema = &document["paths"]["/session/{sessionID}/abort"]["post"]["responses"][
        "200"
    ]["content"]["application/json"]["schema"];
    assert_eq!(
        response_schema["$ref"],
        "#/components/schemas/SessionAbortResponse"
    );
}
