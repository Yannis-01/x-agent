//! Versioned operation discovery for clients that share a plugin's wire types.
use super::{Client, Data, Method, ResponseStyle, SdkError};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Independently optional inputs to an HTTP operation. Some(Value::Null) sends JSON null.
#[derive(Default)]
pub struct CallArgs {
    /// Named path parameters.
    pub path: Option<Value>,
    /// Query string parameters.
    pub query: Option<Value>,
    /// JSON request body.
    pub body: Option<Value>,
}

impl Client {
    pub(crate) async fn call<T: DeserializeOwned, S: ResponseStyle>(
        &self,
        id: &str,
        args: CallArgs,
    ) -> Result<S::Output<T>, SdkError> {
        let lookup = self.request(
            Method::GET,
            "/sdk/operations/{id}",
            Some(serde_json::json!({"id":id})),
            None::<()>,
            None::<()>,
            false,
        )?;
        let mut discovery = self.clone();
        discovery.request_validator = None;
        let (method, template): (String, String) = discovery
            .operation::<_, Data>(lookup, |b| Ok(serde_json::from_slice(b)?))
            .await?;
        if !template.starts_with('/')
            || template.starts_with("//")
            || template.contains(['?', '#', '%', '\\'])
            || template.split('/').any(|s| matches!(s, "." | ".."))
        {
            return Err(SdkError::InvalidInput("invalid operation path"));
        }
        let method = Method::from_bytes(method.as_bytes())
            .map_err(|_| SdkError::InvalidInput("invalid operation method"))?;
        if !matches!(
            method,
            Method::GET
                | Method::HEAD
                | Method::POST
                | Method::PUT
                | Method::PATCH
                | Method::DELETE
        ) {
            return Err(SdkError::InvalidInput("unsupported operation method"));
        }
        let mut request =
            self.request(method, &template, args.path, args.query, args.body, false)?;
        let encoded_id = percent_encoding::utf8_percent_encode(id, super::PATH_SEGMENT).to_string();
        request.headers.insert(
            "x-codeagent-operation-id",
            encoded_id
                .parse()
                .map_err(|_| SdkError::InvalidInput("operation ID"))?,
        );
        self.operation::<T, S>(request, |bytes| {
            self.decode_json(if bytes.is_empty() { b"null" } else { bytes })
        })
        .await
    }
}

#[cfg(test)]
#[path = "../../tests/unit/runtime/call.rs"]
mod tests;
