//! Rust SDK binding for the product's ACP host.
use codeagent_sdk::{ClientOptions, EventData, FetchClient, create_code_agent_client_fetch};
use core_runtime_services::acp::{AcpEventStream, AcpKernel, AcpOperation};
use futures_util::{StreamExt, future::BoxFuture, stream::BoxStream};
use http_body_util::BodyExt;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use std::{io, net::SocketAddr, sync::Arc};

struct SdkKernel {
    v2: FetchClient,
}

/// Connect the product's ACP endpoint to its authenticated Core listener.
pub fn connect(
    address: SocketAddr,
    token: String,
    app_id: Option<String>,
    api_key: Option<String>,
) -> BoxFuture<'static, io::Result<Arc<dyn AcpKernel>>> {
    let mut options = ClientOptions::new(
        format!("http://{address}"),
        app_id.unwrap_or_else(codeagent_sdk::sdk_app_id),
        api_key.unwrap_or_else(codeagent_sdk::sdk_api_key),
    );
    options.auth_token = Some(token);
    Box::pin(acp_sdk_kernel(options))
}

/// Create the ACP transport with explicit SDK connection settings.
pub async fn acp_sdk_kernel(options: ClientOptions) -> io::Result<Arc<dyn AcpKernel>> {
    Ok(Arc::new(SdkKernel {
        v2: create_code_agent_client_fetch(options)
            .await
            .map_err(io::Error::other)?,
    }))
}

impl AcpKernel for SdkKernel {
    fn call(&self, op: AcpOperation, params: Value) -> BoxFuture<'_, io::Result<Value>> {
        Box::pin(async move {
            let contract_id = match op {
                AcpOperation::SessionGetModel => AcpOperation::SessionGet.id(),
                AcpOperation::SessionSelectModel => AcpOperation::SessionUpdate.id(),
                _ => op.id(),
            };
            let contract = core_openapi::Version::V2
                .contracts()
                .find(|c| c.id == contract_id)
                .ok_or_else(|| io::Error::other("unknown Core operation"))?;
            let mut fields = params.as_object().cloned().unwrap_or_default();
            if op == AcpOperation::SessionSelectModel {
                let model = &params["selection"]["model"];
                let id = model["model_id"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("missing model ID"))?;
                fields.remove("selection");
                fields.insert(
                    "model".into(),
                    json!({"providerID":model["provider_id"],"id":id}),
                );
            }
            let mut path = contract.path.to_owned();
            for name in ["sessionID", "requestID"] {
                let placeholder = format!("{{{name}}}");
                if path.contains(&placeholder) {
                    let raw = fields
                        .remove(name)
                        .ok_or_else(|| io::Error::other("missing path parameter"))?;
                    let id = raw
                        .as_str()
                        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
                        .ok_or_else(|| io::Error::other("invalid path parameter"))?;
                    path = path.replace(
                        &placeholder,
                        &utf8_percent_encode(id, NON_ALPHANUMERIC).to_string(),
                    );
                }
            }
            let mut query = json!({});
            if contract.querySchema.is_some() {
                for key in ["directory", "listAll", "includeBundled"] {
                    if let Some(v) = fields.remove(key) {
                        query[key] = v;
                    }
                }
            }
            let body = fields
                .remove("mcpAddRequest")
                .unwrap_or(Value::Object(fields));
            let response = self
                .v2
                .request_checked(
                    contract.method.parse().map_err(io::Error::other)?,
                    &path,
                    Some(&query),
                    contract.requestType.body().is_some().then_some(&body),
                    None,
                )
                .await
                .map_err(io::Error::other)?;
            let bytes = response
                .into_body()
                .collect()
                .await
                .map_err(io::Error::other)?
                .to_bytes();
            if bytes.is_empty() {
                Ok(Value::Null)
            } else {
                let value: Value = serde_json::from_slice(&bytes)?;
                if matches!(
                    op,
                    AcpOperation::SessionGetModel | AcpOperation::SessionSelectModel
                ) {
                    let model = &value["model"];
                    Ok(
                        json!({"model_selection": {"provider_id":model["providerID"], "model_id":model["id"]}}),
                    )
                } else {
                    Ok(value)
                }
            }
        })
    }

    fn events(&self) -> BoxStream<'_, io::Result<Value>> {
        use futures_util::TryStreamExt;
        futures_util::stream::once(self.subscribe_events())
            .try_flatten()
            .boxed()
    }
    fn subscribe_events(&self) -> BoxFuture<'_, io::Result<AcpEventStream<'_>>> {
        Box::pin(async {
            let options = codeagent_sdk::SseOptions {
                // A cursorless global stream cannot replay a missed turn completion.
                max_retries: Some(0),
                ..Default::default()
            };
            let mut events = self
                .v2
                .sse("/global/event", None, options)
                .await
                .map_err(io::Error::other)?;
            // The SDK opens the HTTP connection on first poll. Keep this frame in case
            // it already contains a business event rather than the connection notice.
            let first = events
                .next()
                .await
                .ok_or_else(|| io::Error::other("Core event stream closed"))?
                .map_err(io::Error::other)?;
            Ok(futures_util::stream::once(async move { Ok(first) })
                .chain(events)
                .filter_map(|item| async {
                    match item {
                        Ok(EventData::Known(v) | EventData::Json(v)) => {
                            v.get("payload").cloned().map(Ok)
                        }
                        Ok(EventData::Raw(_)) => None,
                        Err(e) => Some(Err(io::Error::other(e))),
                    }
                })
                .boxed())
        })
    }
}
