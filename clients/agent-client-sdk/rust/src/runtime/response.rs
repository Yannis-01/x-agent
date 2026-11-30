use super::{Client, EventStream, SdkError, SseOptions, TransportBody};
use bytes::Bytes;
use http::{Method, Request, Response};
use serde_json::Value;

/// An HTTP result with the original request and buffered response.
pub struct FieldsResponse<T> {
    pub data: Option<T>,
    pub error: Option<SdkError>,
    pub request: Request<Bytes>,
    pub response: Response<Bytes>,
}

impl<T> std::fmt::Debug for FieldsResponse<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FieldsResponse")
            .field("status", &self.response.status())
            .field("has_data", &self.data.is_some())
            .finish_non_exhaustive()
    }
}

#[doc(hidden)]
pub trait ResponseStyle {
    type Output<T>;

    fn output<T>(
        result: Result<T, SdkError>,
        request: Request<Bytes>,
        response: Response<Bytes>,
    ) -> Result<Self::Output<T>, SdkError>;
}

#[derive(Clone)]
pub struct Fields;

impl ResponseStyle for Fields {
    type Output<T> = FieldsResponse<T>;

    fn output<T>(
        result: Result<T, SdkError>,
        request: Request<Bytes>,
        response: Response<Bytes>,
    ) -> Result<Self::Output<T>, SdkError> {
        let (data, error) = match result {
            Ok(data) => (Some(data), None),
            Err(error) => (None, Some(error)),
        };
        Ok(FieldsResponse {
            data,
            error,
            request,
            response,
        })
    }
}

#[derive(Clone)]
pub struct Data;

impl ResponseStyle for Data {
    type Output<T> = T;

    fn output<T>(
        result: Result<T, SdkError>,
        _: Request<Bytes>,
        _: Response<Bytes>,
    ) -> Result<Self::Output<T>, SdkError> {
        result
    }
}

/// Raw HTTP client for a versioned CodeAgent API.
#[derive(Clone)]
pub struct FetchClient(pub(crate) Client);

macro_rules! verb {
    ($name:ident, $method:ident) => {
        pub async fn $name(
            &self,
            path: &str,
            query: Option<&Value>,
            body: Option<&Value>,
        ) -> Result<Response<TransportBody>, SdkError> {
            let request = self.0.request(
                Method::$method,
                checked_path(path)?,
                None::<()>,
                query,
                body,
                false,
            )?;
            self.0.send_http(&request, None).await
        }
    };
}

impl FetchClient {
    verb!(get, GET);
    verb!(post, POST);
    verb!(put, PUT);
    verb!(patch, PATCH);
    verb!(delete, DELETE);

    pub async fn sse(
        &self,
        path: &str,
        query: Option<&Value>,
        options: SseOptions,
    ) -> Result<EventStream<Value>, SdkError> {
        let request = self.0.request(
            Method::GET,
            checked_path(path)?,
            None::<()>,
            query,
            None::<()>,
            true,
        )?;
        self.0.sse(request, options).await
    }
}

fn checked_path(path: &str) -> Result<&str, SdkError> {
    if !path.starts_with('/') || path.contains(['?', '#']) {
        return Err(SdkError::InvalidInput("relative API path"));
    }
    Ok(path)
}
