use crate::{
    Contract, RequestType, Version,
    schemas::{self, Catalog, invalid},
};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// Builds a complete OpenAPI document for the selected built-in contract version.
pub fn export_openapi(version: Version) -> serde_json::Result<Value> {
    export_openapi_with_contracts(version, std::iter::empty())
}

/// Exports built-in and explicitly supplied declarations without a running service.
pub fn export_openapi_with_contracts<'a>(
    version: Version,
    additional: impl IntoIterator<Item = &'a Contract>,
) -> serde_json::Result<Value> {
    let mut catalog = Catalog::new(version)?;
    let mut paths = Map::new();
    let mut operations = HashSet::new();
    let mut path_templates = HashMap::new();
    let builtins = version
        .contracts()
        .map(|contract| -> &'a Contract { contract });
    for contract in builtins.chain(additional) {
        let mut template = String::new();
        let mut remaining = contract.path;
        while let Some((prefix, placeholder)) = remaining.split_once('{') {
            let Some((_, suffix)) = placeholder.split_once('}') else {
                return Err(invalid(format!(
                    "unclosed OpenAPI path parameter in {}",
                    contract.path
                )));
            };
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
        let path = paths.entry(contract.path).or_insert_with(|| json!({}));
        if path.get(&method).is_some() || !operations.insert(contract.id) {
            return Err(invalid(format!(
                "duplicate OpenAPI operation {}",
                contract.id
            )));
        }
        path[method] = export_operation(contract, &mut catalog)?;
    }
    let mut document = schemas::document(version)?;
    document["paths"] = Value::Object(paths);
    document["components"]["schemas"] = Value::Object(catalog.definitions);
    Ok(document)
}

fn export_operation(contract: &Contract, catalog: &mut Catalog) -> serde_json::Result<Value> {
    let mut response = json!({ "description": contract.response.description });
    if let Some(schema) = contract.response.schema {
        let media = match contract.response.kind {
            "json" => "application/json",
            "sse" => "text/event-stream",
            other => return Err(invalid(format!("unsupported response kind {other}"))),
        };
        response["content"] = json!({
            media: { "schema": catalog.payload(schema, contract.responseType, true)? },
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
    if contract.id == "server.reload" && contract.response.status == 200 {
        value["responses"]["207"] = value["responses"]["200"].clone();
        value["responses"]["207"]["description"] = json!("部分扩展重新加载失败");
    }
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
            parameters.extend(catalog.parameters(schema, location)?);
        }
    }
    if !parameters.is_empty() {
        value["parameters"] = json!(parameters);
    }
    if let RequestType::Json { name, body } = contract.requestType {
        value["requestBody"] = json!({
            "required": body.required,
            "content": {
                "application/json": { "schema": catalog.payload(body.schema, name, false)? },
            },
        });
    }
    Ok(value)
}
