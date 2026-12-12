use super::{Client, EventStream, SdkError, SseOptions, TransportBody};
use bytes::Bytes;
use http::{Method, Request, Response};
use serde_json::Value;
use url::Url;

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
            self.0.raw_response(&request, false).await
        }
    };
}

impl FetchClient {
    /// Sends a request with per-request options merged over the client defaults.
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        query: Option<&Value>,
        body: Option<&Value>,
        options: Option<&crate::RequestOptions>,
    ) -> Result<Response<TransportBody>, SdkError> {
        let request = self.prepare(method, path, query, body, options)?;
        self.0.raw_response(&request, false).await
    }

    /// Streams successful responses and converts non-2xx responses to SDK errors.
    /// Error interceptors receive the final request and up to 8 KiB of diagnostic body.
    pub async fn request_checked(
        &self,
        method: Method,
        path: &str,
        query: Option<&Value>,
        body: Option<&Value>,
        options: Option<&crate::RequestOptions>,
    ) -> Result<Response<TransportBody>, SdkError> {
        let request = self.prepare(method, path, query, body, options)?;
        self.0.raw_response(&request, true).await
    }

    fn prepare(
        &self,
        method: Method,
        path: &str,
        query: Option<&Value>,
        body: Option<&Value>,
        options: Option<&crate::RequestOptions>,
    ) -> Result<super::PreparedRequest, SdkError> {
        let mut request =
            self.0
                .request(method, checked_path(path)?, None::<()>, query, body, false)?;
        if let Some(options) = options {
            request.apply(options);
        }
        Ok(request)
    }

    verb!(get, GET);
    verb!(post, POST);
    verb!(put, PUT);
    verb!(patch, PATCH);
    verb!(delete, DELETE);
    verb!(head, HEAD);
    verb!(options, OPTIONS);
    verb!(connect, CONNECT);
    verb!(trace, TRACE);

    /// Subscribes to a server-sent event stream with a GET request.
    pub async fn sse(
        &self,
        path: &str,
        query: Option<&Value>,
        options: SseOptions,
    ) -> Result<EventStream<Value>, SdkError> {
        self.sse_method(Method::GET, path, query, None, options)
            .await
    }

    pub async fn sse_get(
        &self,
        path: &str,
        query: Option<&Value>,
        options: SseOptions,
    ) -> Result<EventStream<Value>, SdkError> {
        self.sse_method(Method::GET, path, query, None, options)
            .await
    }

    pub async fn sse_frames(
        &self,
        path: &str,
        query: Option<&Value>,
        options: SseOptions,
    ) -> Result<super::CursorEventStream<Value>, SdkError> {
        let request = self.0.request(
            Method::GET,
            checked_path(path)?,
            None::<()>,
            query,
            None::<&Value>,
            true,
        )?;
        self.0.sse_frames(request, options).await
    }

    pub async fn sse_post(
        &self,
        path: &str,
        query: Option<&Value>,
        body: Option<&Value>,
        options: SseOptions,
    ) -> Result<EventStream<Value>, SdkError> {
        self.sse_method(Method::POST, path, query, body, options)
            .await
    }

    pub async fn sse_put(
        &self,
        path: &str,
        query: Option<&Value>,
        body: Option<&Value>,
        options: SseOptions,
    ) -> Result<EventStream<Value>, SdkError> {
        self.sse_method(Method::PUT, path, query, body, options)
            .await
    }

    pub async fn sse_patch(
        &self,
        path: &str,
        query: Option<&Value>,
        body: Option<&Value>,
        options: SseOptions,
    ) -> Result<EventStream<Value>, SdkError> {
        self.sse_method(Method::PATCH, path, query, body, options)
            .await
    }

    pub async fn sse_delete(
        &self,
        path: &str,
        query: Option<&Value>,
        body: Option<&Value>,
        options: SseOptions,
    ) -> Result<EventStream<Value>, SdkError> {
        self.sse_method(Method::DELETE, path, query, body, options)
            .await
    }

    /// Subscribes to a server-sent event stream with any HTTP method.
    pub async fn sse_method(
        &self,
        method: Method,
        path: &str,
        query: Option<&Value>,
        body: Option<&Value>,
        options: SseOptions,
    ) -> Result<EventStream<Value>, SdkError> {
        let request = self
            .0
            .request(method, checked_path(path)?, None::<()>, query, body, true)?;
        self.0.sse(request, options).await
    }

    /// Interceptor hooks shared by every clone of this client.
    pub fn interceptors(&self) -> &crate::runtime::Interceptors {
        self.0.interceptors()
    }

    /// The resolved base URL, including the `/api/vN` prefix.
    pub fn base_url(&self) -> &Url {
        self.0.base_url()
    }

    /// Builds the full request URL for `path` and `query` without sending it.
    /// Unlike real requests this does not inject the `directory` parameter.
    pub fn build_url(&self, path: &str, query: Option<&Value>) -> Result<String, SdkError> {
        self.0.build_url(checked_path(path)?, query)
    }
}

fn checked_path(path: &str) -> Result<&str, SdkError> {
    if !path.starts_with('/') || path.contains(['?', '#']) {
        return Err(SdkError::InvalidInput("relative API path"));
    }
    Ok(path)
}
