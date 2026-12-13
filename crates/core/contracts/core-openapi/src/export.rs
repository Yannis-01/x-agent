use crate::{
    Contract, RequestType, Version,
    schemas::{self, Components, invalid},
};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// Builds a complete OpenAPI document for the selected version, including linked plugins.
pub fn export_openapi(version: Version) -> serde_json::Result<Value> {
    export_openapi_with_contracts(version, std::iter::empty())
}

/// Exports built-in and explicitly supplied declarations without a running service.
pub fn export_openapi_with_contracts<'a>(
    version: Version,
    additional: impl IntoIterator<Item = &'a Contract>,
) -> serde_json::Result<Value> {
    version.validate_plugin_routes()?;
    export(
        Components::new()?,
        version
            .contracts()
            .map(|c| (c, c.visibility == "public"))
            .chain(additional.into_iter().map(|c| (c, true))),
    )
}

/// Builds the internal v2 document for a given server build version.
pub fn export_internal_openapi(build_version: &str) -> serde_json::Result<Value> {
    Version::V2.validate_plugin_routes()?;
    let mut components = Components::new()?;
    for schema in [
        crate::Schema::of::<core_wire::responses::app::AgentInfo>(),
        crate::Schema::of::<core_wire::responses::config::ConfigInfo>(),
        crate::Schema::of::<core_wire::responses::permission::PermissionRequest>(),
        crate::Schema::of::<core_wire::responses::session::SessionChangedFileStatus>(),
        crate::Schema::of::<core_wire::events::global::GlobalEvent>(),
    ] {
        components.payload(schema, true)?;
    }
    let mut document = export(
        components,
        Version::V2
            .contracts()
            .map(|c| (c, c.visibility == "internal")),
    )?;
    document["info"]["version"] = json!(build_version);
    Ok(document)
}

fn export<'a>(
    mut components: Components,
    contracts: impl Iterator<Item = (&'a Contract, bool)>,
) -> serde_json::Result<Value> {
    let mut paths = Map::new();
    let mut operations = HashSet::new();
    let mut path_templates = HashMap::new();
    let mut routes = HashMap::new();
    for (contract, include) in contracts {
        let mut captures = Vec::new();
        let mut template = String::new();
        let mut remaining = contract.path;
        while let Some((prefix, placeholder)) = remaining.split_once('{') {
            let Some((name, suffix)) = placeholder.split_once('}') else {
                return Err(invalid(format!(
                    "unclosed OpenAPI path parameter in {}",
                    contract.path
                )));
            };
            captures.push(name);
            template.push_str(prefix);
            template.push_str("{}");
            remaining = suffix;
        }
        template.push_str(remaining);
        if let Some(previous) = path_templates.insert(template, contract.path)
            && previous != contract.path
        {
            return Err(invalid(format!(
                "equivalent OpenAPI paths {previous} and {}",
                contract.path
            )));
        }
        let method = contract.method.to_ascii_lowercase();
        if !operations.insert(contract.id) {
            return Err(invalid(format!(
                "duplicate OpenAPI operation {}",
                contract.id
            )));
        }
        if let Some(previous) = routes.insert((contract.path, method.clone()), contract.id) {
            return Err(invalid(format!(
                "duplicate OpenAPI route {} {} for {previous} and {}",
                contract.method, contract.path, contract.id
            )));
        }
        if include {
            let path = paths.entry(contract.path).or_insert_with(|| json!({}));
            path[method] = export_operation(contract, &captures, &mut components)?;
        }
    }
    add_catalog_updated_schema(&mut components);
    let mut document = schemas::document();
    document["paths"] = Value::Object(paths);
    document["components"]["schemas"] = Value::Object(components.definitions);
    Ok(document)
}

// The host registers this additive SSE event alongside the shared wire events.
fn add_catalog_updated_schema(components: &mut Components) {
    let Some(variants) = components
        .definitions
        .get_mut("Event")
        .and_then(|event| event.get_mut("oneOf"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    variants.push(json!({"$ref": "#/components/schemas/EventCatalogUpdated"}));
    components.definitions.insert("EventCatalogUpdated".into(), json!({
        "type": "object",
        "description": "The model catalog changed. Reload the provider catalog for the event stream's scope.",
        "required": ["id", "type", "properties"],
        "additionalProperties": false,
        "properties": {
            "id": {"type": "string"},
            "type": {"type": "string", "const": "CatalogUpdated"},
            "properties": {"type": "object", "properties": {}, "additionalProperties": false}
        }
    }));
}

fn export_operation(
    contract: &Contract,
    captures: &[&str],
    components: &mut Components,
) -> serde_json::Result<Value> {
    let mut response = json!({ "description": contract.response.description });
    if let Some(schema) = contract.response.schema {
        let media = match contract.response.kind {
            "json" => "application/json",
            "sse" => "text/event-stream",
            other => return Err(invalid(format!("unsupported response kind {other}"))),
        };
        response["content"] = json!({
            media: { "schema": components.payload(schema, true)? },
        });
    }
    let mut value = json!({
        "operationId": contract.id,
        "tags": contract.tags,
        "summary": contract.summary,
        "responses": { contract.response.status.to_string(): response },
        "x-codeagent-response-kind": contract.response.kind,
        "x-codeagent-auth-kind": contract.auth.kind,
        "x-codeagent-visibility": contract.visibility,
        "x-codeagent-capability": {
            "resource": contract.capability.resource,
            "action": contract.capability.action,
        },
    });
    if let Some(description) = contract.description {
        value["description"] = json!(description);
    }
    if let Some(client_method) = contract.clientMethod {
        value["x-codeagent-client-method"] = json!(client_method);
    }
    if let Some(scope) = contract.auth.scope {
        value["x-codeagent-auth-scope"] = json!(scope);
    }
    if contract.auth.kind != "public" {
        value["security"] = json!([{ "bearerAuth": [] }]);
    }
    let mut parameters = Vec::new();
    for (location, schema) in [
        ("path", contract.paramsSchema),
        ("query", contract.querySchema),
    ] {
        if let Some(schema) = schema {
            parameters.extend(components.parameters(schema, location)?);
        }
    }
    let declared: HashSet<_> = parameters
        .iter()
        .filter(|p| p["in"] == "path")
        .filter_map(|p| p["name"].as_str())
        .collect();
    for &name in captures {
        if !declared.contains(name) {
            return Err(invalid(format!(
                "{}: missing path parameter {name}",
                contract.id
            )));
        }
    }
    for name in declared {
        if !captures.contains(&name) {
            return Err(invalid(format!(
                "{}: unexpected path parameter {name}",
                contract.id
            )));
        }
    }
    if !parameters.is_empty() {
        value["parameters"] = json!(parameters);
    }
    if let RequestType::Json { body, .. } = contract.requestType {
        value["requestBody"] = json!({
            "required": body.required,
            "content": {
                "application/json": { "schema": components.payload(body.schema, false)? },
            },
        });
    }
    Ok(value)
}
