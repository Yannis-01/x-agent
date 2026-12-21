//! V2 provider operations on the model-custom Settings and runtime publication path.

use crate::{
    ProbeError, ProbeReply,
    provider_store::{
        CandidateUnavailable, DeclaredCandidate, ProviderMutation, ProviderPatch, StoreError,
    },
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, FromRequestParts},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{MethodFilter, on},
};
use configuration_and_feature_flags_contracts::settings::Document;
use core_wire::responses::config::{ProviderInfo, ProviderInfoSource, ProviderInfoStatus};
use model_providers_contracts::{requests::provider::*, responses::provider::*};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{collections::BTreeMap, future::Future};

#[cfg(test)]
#[path = "../tests/unit/provider_api.rs"]
mod tests;

/// A request authenticated and scoped by the host. Domain logic and wire formats live here.
pub trait ProviderRequest: Send + 'static {
    fn mutate(
        self,
        id: String,
        mutation: ProviderMutation,
    ) -> impl Future<Output = Result<(), Response>> + Send;
    fn credential_status(self, id: String) -> impl Future<Output = Result<bool, Response>> + Send;
    fn probe(
        self,
        body: ProviderTestRequest,
    ) -> impl Future<Output = Result<Result<ProbeReply, ProbeError>, Response>> + Send;
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Add,
    Edit,
    Delete,
    ModelAdd,
    ModelEdit,
    ModelDelete,
    AuthGet,
    AuthSet,
    AuthRemove,
    Enable,
    Disable,
    Test,
}

pub(crate) const ROUTES: [(&str, Method, Operation); 12] = [
    ("/api/v2/provider/add", Method::POST, Operation::Add),
    ("/api/v2/provider/edit", Method::PATCH, Operation::Edit),
    ("/api/v2/provider/delete", Method::DELETE, Operation::Delete),
    (
        "/api/v2/provider/model/add",
        Method::POST,
        Operation::ModelAdd,
    ),
    (
        "/api/v2/provider/model/edit",
        Method::PATCH,
        Operation::ModelEdit,
    ),
    (
        "/api/v2/provider/model/delete",
        Method::DELETE,
        Operation::ModelDelete,
    ),
    (
        "/api/v2/provider/auth/get",
        Method::POST,
        Operation::AuthGet,
    ),
    (
        "/api/v2/provider/auth/set",
        Method::POST,
        Operation::AuthSet,
    ),
    (
        "/api/v2/provider/auth/remove",
        Method::POST,
        Operation::AuthRemove,
    ),
    ("/api/v2/provider/enable", Method::POST, Operation::Enable),
    ("/api/v2/provider/disable", Method::POST, Operation::Disable),
    ("/api/v2/provider/test", Method::POST, Operation::Test),
];

/// Classify only registered operations. The auth query is a read even though it uses POST.
fn operation(method: &Method, path: &str) -> Option<Operation> {
    ROUTES
        .iter()
        .find(|(route, verb, _)| {
            (*route == path || template_matches(route, path)) && verb == method
        })
        .map(|(_, _, operation)| *operation)
}

/// 访问中间件可能只拿到实际路径；模板中的 `{param}` 匹配单一路径段。
fn template_matches(template: &str, actual: &str) -> bool {
    let mut template = template.trim_matches('/').split('/');
    let mut actual = actual.trim_matches('/').split('/');
    loop {
        match (template.next(), actual.next()) {
            (None, None) => return true,
            (Some(template), Some(actual))
                if template.starts_with('{') && template.ends_with('}') || template == actual =>
            {
                continue;
            }
            _ => return false,
        }
    }
}

pub fn is_read(method: &Method, path: &str) -> bool {
    operation(method, path) == Some(Operation::AuthGet)
}

pub fn is_write(method: &Method, path: &str) -> bool {
    operation(method, path).is_some_and(|operation| operation != Operation::AuthGet)
}

pub fn routes<S, R>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
    R: ProviderRequest + FromRequestParts<S>,
{
    ROUTES
        .into_iter()
        .fold(Router::new(), |router, (path, method, operation)| {
            router.route(
                path,
                on(
                    MethodFilter::try_from(method).expect("provider method"),
                    handle::<R>,
                )
                .layer(Extension(operation)),
            )
        })
        .layer(DefaultBodyLimit::max(16 * 1024))
}

async fn handle<R: ProviderRequest>(
    request: R,
    Extension(operation): Extension<Operation>,
    Json(body): Json<Value>,
) -> Response {
    match dispatch(request, operation, body).await {
        Ok(response) | Err(response) => response,
    }
}

pub(crate) async fn dispatch<R: ProviderRequest>(
    request: R,
    op: Operation,
    body: Value,
) -> Result<Response, Response> {
    use Operation::*;
    match op {
        AuthGet => {
            let body: ProviderAuthGetRequest = decode(body)?;
            let authenticated = request.credential_status(body.provider_id.clone()).await?;
            Ok(reply(ProviderAuthStatusResponse {
                provider_id: body.provider_id,
                authenticated,
            }))
        }
        Test => {
            let result = request.probe(decode(body)?).await?;
            let response = match result {
                Ok(result) => ProviderTestResponse {
                    success: true,
                    response: Some(result.text),
                    time: Some(result.elapsed_ms as f64),
                    message: None,
                },
                Err(ProbeError::InvalidModel) => return Err(invalid()),
                Err(error) => ProviderTestResponse {
                    success: false,
                    response: None,
                    time: None,
                    message: Some(match error {
                        ProbeError::Failed(reason) => format!("Test failed: {reason}"),
                        ProbeError::CallFailed(error) => format!("Test failed: {}", error.code),
                        ProbeError::InvalidModel => unreachable!(),
                    }),
                },
            };
            Ok(reply(response))
        }
        _ => {
            let (id, model_id, mutation) = mutation(op, body)?;
            request.mutate(id.clone(), mutation).await?;
            Ok(reply(ProviderCrudResponse {
                success: true,
                message: "Provider configuration saved".into(),
                data: Some(ProviderCrudResponseData {
                    provider_id: Some(id),
                    model_id,
                    name: None,
                }),
            }))
        }
    }
}

fn mutation(
    op: Operation,
    body: Value,
) -> Result<(String, Option<String>, ProviderMutation), Response> {
    use Operation::*;
    let (id, result) = match op {
        Add => {
            let request: ProviderAddRequest = decode(body)?;
            let models = request
                .models
                .unwrap_or_default()
                .into_iter()
                .map(|(id, model)| Ok((id, model_fields(model)?)))
                .collect::<Result<_, Response>>()?;
            (
                request.provider_id,
                configure(
                    true,
                    request.api,
                    request.npm,
                    request.name,
                    request.env,
                    request.options,
                    models,
                )?,
            )
        }
        Edit => {
            let request: ProviderEditRequest = decode(body)?;
            (
                request.provider_id,
                configure(
                    false,
                    request.api,
                    request.npm,
                    request.name,
                    request.env,
                    request.options,
                    BTreeMap::new(),
                )?,
            )
        }
        Delete => (
            decode::<ProviderDeleteRequest>(body)?.provider_id,
            ProviderMutation::Remove,
        ),
        ModelAdd | ModelEdit => {
            let (id, model_id, fields) = if op == ModelAdd {
                let request: ModelAddRequest = decode(body)?;
                let fields = model_fields(serde_json::to_value(&request).map_err(|_| invalid())?)?;
                (request.provider_id, request.model_id, fields)
            } else {
                let request: ModelEditRequest = decode(body)?;
                let fields = model_fields(serde_json::to_value(&request).map_err(|_| invalid())?)?;
                if let Some(id) = request.new_model_id.filter(|id| id != &request.model_id) {
                    return Ok((
                        request.provider_id,
                        Some(id.clone()),
                        ProviderMutation::RenameModel {
                            previous: request.model_id,
                            id,
                            fields,
                        },
                    ));
                }
                (request.provider_id, request.model_id, fields)
            };
            return Ok((
                id,
                Some(model_id.clone()),
                ProviderMutation::ConfigureModel {
                    id: model_id,
                    fields,
                    add: op == ModelAdd,
                },
            ));
        }
        ModelDelete => {
            let request: ModelDeleteRequest = decode(body)?;
            return Ok((
                request.provider_id,
                Some(request.model_id.clone()),
                ProviderMutation::DeleteModel(request.model_id),
            ));
        }
        AuthSet => {
            let request: ProviderAuthSetRequest = decode(body)?;
            if request.auth.key.trim().is_empty() {
                return Err(invalid());
            }
            (
                request.provider_id,
                ProviderMutation::SetCredential(Some(request.auth.key.into())),
            )
        }
        AuthRemove => (
            decode::<ProviderAuthRemoveRequest>(body)?.provider_id,
            ProviderMutation::ClearAllCredentials,
        ),
        Enable => (
            decode::<ProviderEnableRequest>(body)?.provider_id,
            change_enabled(true),
        ),
        Disable => (
            decode::<ProviderDisableRequest>(body)?.provider_id,
            change_enabled(false),
        ),
        AuthGet | Test => unreachable!(),
    };
    Ok((id, None, result))
}

fn change_enabled(enabled: bool) -> ProviderMutation {
    ProviderMutation::Edit(ProviderPatch {
        disabled: Some(!enabled),
        ..ProviderPatch::default()
    })
}

fn configure(
    create: bool,
    api: Option<String>,
    npm: Option<String>,
    name: Option<String>,
    env: Option<Vec<String>>,
    options: Option<BTreeMap<String, Value>>,
    models: BTreeMap<String, Document>,
) -> Result<ProviderMutation, Response> {
    let mut options = options.unwrap_or_default();
    let base_url = optional_string(&mut options, "baseURL")?;
    let api_key = optional_string(&mut options, "apiKey")?;
    let protocol = optional_string(&mut options, "protocol")?.or(match npm.as_deref() {
        None | Some("@ai-sdk/openai-compatible") => None,
        Some("@ai-sdk/openai") => Some("openai-chat".into()),
        _ => return Err(invalid()),
    });
    // Process environment credentials can only be configured through local Settings.
    if env.is_some_and(|names| !names.is_empty()) {
        return Err(invalid());
    }
    Ok(ProviderMutation::Configure {
        create,
        name,
        models,
        patch: ProviderPatch {
            api_base_url: base_url.or(api),
            protocol,
            credential_ref: api_key.map(Into::into),
            extra_body: options.remove("extraBody").map(decode).transpose()?,
            extra_metadata: options.remove("extraMetadata").map(decode).transpose()?,
            metadata_passthrough: options
                .remove("metadataPassthrough")
                .map(decode)
                .transpose()?,
            ..ProviderPatch::default()
        },
    })
}

fn optional_string(
    values: &mut BTreeMap<String, Value>,
    key: &str,
) -> Result<Option<String>, Response> {
    match values.remove(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        _ => Err(invalid()),
    }
}

fn model_fields(value: Value) -> Result<Document, Response> {
    let mut source = value.as_object().ok_or_else(invalid)?.clone();
    if let Some(Value::Object(limit)) = source.remove("limit") {
        for key in ["context", "output"] {
            if let Some(value) = limit.get(key) {
                source.entry(key).or_insert_with(|| value.clone());
            }
        }
    }
    let mut fields = serde_json::Map::new();
    for (input, setting) in [
        ("name", "name"),
        ("context", "contextWindow"),
        ("output", "maxOutputTokens"),
        ("tool_call", "toolCall"),
        ("attachment", "attachment"),
        ("reasoning", "reasoning"),
        ("temperature", "temperature"),
        ("cost_input", "costInput"),
        ("cost_output", "costOutput"),
    ] {
        if let Some(value) = source.remove(input) {
            if matches!(input, "context" | "output")
                && !value
                    .as_u64()
                    .is_some_and(|value| value > 0 && value <= u64::from(u32::MAX))
            {
                return Err(invalid());
            }
            if input == "name"
                && !value.as_str().is_some_and(|name| {
                    !name.trim().is_empty() && !name.chars().any(char::is_control)
                })
            {
                return Err(invalid());
            }
            fields.insert(setting.into(), value);
        }
    }
    serde_json::from_value(Value::Object(fields)).map_err(|_| invalid())
}

fn decode<T: DeserializeOwned>(body: Value) -> Result<T, Response> {
    serde_json::from_value(body).map_err(|_| invalid())
}

fn reply<T: serde::Serialize>(value: T) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

fn invalid() -> Response {
    (
        StatusCode::BAD_REQUEST,
        reply(ProviderCrudResponse {
            success: false,
            message: StoreError::InvalidRequest.reason().into(),
            data: None,
        }),
    )
        .into_response()
}

/// Project published Settings onto the V2 management view, including providers with no models.
pub fn project_configuration(
    providers: &mut Vec<ProviderInfo>,
    declared: BTreeMap<String, DeclaredCandidate>,
) {
    for (id, entry) in declared {
        let provider = match providers.iter().position(|provider| provider.id == id) {
            Some(index) if providers[index].source == Some(ProviderInfoSource::Custom) => {
                &mut providers[index]
            }
            Some(_) => continue,
            None => {
                providers.push(ProviderInfo {
                    id,
                    name: entry.name.clone(),
                    source: Some(ProviderInfoSource::Custom),
                    env: Vec::new(),
                    key: None,
                    options: BTreeMap::new(),
                    models: BTreeMap::new(),
                    status: None,
                    read_only: None,
                });
                providers.last_mut().expect("just added provider")
            }
        };
        provider.name = entry.name;
        provider.read_only = Some(entry.read_only);
        provider.status = Some(
            if provider
                .models
                .values()
                .any(|model| !model.additional_properties.contains_key("disabled"))
            {
                ProviderInfoStatus::Available
            } else {
                match entry.unavailable_reason {
                    CandidateUnavailable::Disabled => ProviderInfoStatus::Disabled,
                    CandidateUnavailable::MissingCredential => ProviderInfoStatus::MissingAuth,
                    CandidateUnavailable::MissingModel if !entry.credential_configured => {
                        ProviderInfoStatus::MissingAuth
                    }
                    _ => ProviderInfoStatus::Error,
                }
            },
        );
        if let Some(url) = entry.base_url {
            provider.options.insert("baseURL".into(), url.into());
        }
        for (id, name) in entry.model_names {
            if let Some(row) = provider.models.get_mut(&id) {
                row.additional_properties.insert("name".into(), name.into());
            }
        }
    }
}
