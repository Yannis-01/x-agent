//! 回环 HTTP 与 WebSocket 传输，不向非回环地址或重定向发送令牌。

use crate::{ClientError, ProblemDetails};
use bytes::Bytes;
use http::{HeaderValue, Method, Request, StatusCode, header};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Response, body::Incoming};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{net::SocketAddr, time::Duration};
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{client::IntoClientRequest, protocol::WebSocketConfig},
};

pub(crate) const MAX_EVENT_BYTES: usize = 1_048_576;
const MAX_RESPONSE_BYTES: usize = 16 * 1_048_576;
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 持有固定回环地址及有界传输配置，业务客户端通过它发出公开协议请求。
#[derive(Clone)]
pub(crate) struct LoopbackTransport {
    address: SocketAddr,
    authorization: Option<HeaderValue>,
    http: Client<HttpConnector, Full<Bytes>>,
}

impl LoopbackTransport {
    pub(crate) fn new(address: SocketAddr, token: Option<&str>) -> Result<Self, ClientError> {
        if !address.ip().is_loopback() {
            return Err(ClientError::NonLoopback);
        }
        if token.is_some_and(|token| {
            token.is_empty() || token.bytes().any(|value| !value.is_ascii_graphic())
        }) {
            return Err(ClientError::InvalidToken);
        }
        let authorization = token
            .map(|token| {
                let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| ClientError::InvalidToken)?;
                // 将认证头标记为敏感值，避免 HTTP 调试输出打印令牌。
                value.set_sensitive(true);
                Ok::<_, ClientError>(value)
            })
            .transpose()?;
        let mut connector = HttpConnector::new();
        connector.set_connect_timeout(Some(REQUEST_TIMEOUT));
        Ok(Self {
            address,
            authorization,
            http: Client::builder(TokioExecutor::new()).build(connector),
        })
    }

    pub(crate) async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        json: Option<Value>,
    ) -> Result<T, ClientError> {
        self.json_with_timeout(method, path, json, REQUEST_TIMEOUT)
            .await
    }

    pub(crate) fn address(&self) -> SocketAddr {
        self.address
    }

    pub(crate) async fn json_with_timeout<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        json: Option<Value>,
        request_timeout: Duration,
    ) -> Result<T, ClientError> {
        self.json_with_status(method, path, json, request_timeout, None)
            .await
    }

    pub(crate) async fn json_with_status<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        json: Option<Value>,
        request_timeout: Duration,
        expected: Option<StatusCode>,
    ) -> Result<T, ClientError> {
        timeout(request_timeout, async {
            let response = self
                .http_request(method, path, json, "application/json")
                .await?;
            if expected.is_some_and(|status| status != response.status()) {
                return Err(ClientError::HttpStatus(response.status().as_u16()));
            }
            let body = limited_body(response).await?;
            serde_json::from_slice(&body).map_err(ClientError::Decode)
        })
        .await
        .map_err(|_| ClientError::Timeout)?
    }

    pub(crate) async fn post_no_content(&self, path: &str, body: Value) -> Result<(), ClientError> {
        let response = timeout(
            REQUEST_TIMEOUT,
            self.http_request(Method::POST, path, Some(body), "application/json"),
        )
        .await
        .map_err(|_| ClientError::Timeout)??;
        if response.status() != StatusCode::NO_CONTENT {
            return Err(ClientError::HttpStatus(response.status().as_u16()));
        }
        Ok(())
    }

    /// 权限敏感命令只接受预期的 JSON 成功回执，并在读取正文时限制大小。
    pub(crate) async fn post_json_receipt<T: DeserializeOwned>(
        &self,
        path: &str,
        body: Value,
        deadline: Duration,
        limit: usize,
    ) -> Result<T, ClientError> {
        timeout(deadline, async {
            let response = self
                .http_request(Method::POST, path, Some(body), "application/json")
                .await?;
            if response.status() != StatusCode::OK {
                return Err(ClientError::HttpStatus(response.status().as_u16()));
            }
            let mut content_types = response.headers().get_all(header::CONTENT_TYPE).iter();
            let json = content_types
                .next()
                .and_then(|value| value.to_str().ok()?.parse::<mime::Mime>().ok())
                .is_some_and(|media| {
                    media.essence_str() == "application/json" && {
                        let mut params = media.params();
                        match params.next() {
                            None => true,
                            Some((name, value)) => {
                                name == mime::CHARSET
                                    && value == mime::UTF_8
                                    && params.next().is_none()
                            }
                        }
                    }
                });
            if !json
                || content_types.next().is_some()
                || response.headers().contains_key(header::CONTENT_ENCODING)
            {
                return Err(ClientError::Protocol("unexpected JSON receipt media type"));
            }
            let body = body_with_limit(response, limit).await?;
            serde_json::from_slice(&body).map_err(ClientError::Decode)
        })
        .await
        .map_err(|_| ClientError::Timeout)?
    }

    pub(crate) async fn download_zip(&self, path: &str, size: usize) -> Result<Bytes, ClientError> {
        timeout(REQUEST_TIMEOUT, async {
            let response = self
                .http_request(Method::GET, path, None, "application/zip")
                .await?;
            let mut kinds = response.headers().get_all(header::CONTENT_TYPE).iter();
            let kind = kinds.next().and_then(|value| value.to_str().ok());
            if response.status() != StatusCode::OK
                || !kind.is_some_and(|kind| kind.eq_ignore_ascii_case("application/zip"))
                || kinds.next().is_some()
                || response.headers().contains_key(header::CONTENT_ENCODING)
            {
                return Err(ClientError::Protocol("unexpected ZIP export response"));
            }
            let bytes = body_with_limit(response, size).await?;
            if bytes.len() != size || !bytes.starts_with(b"PK\x03\x04") {
                return Err(ClientError::Protocol(
                    "ZIP content does not match its receipt",
                ));
            }
            Ok(bytes)
        })
        .await
        .map_err(|_| ClientError::Timeout)?
    }

    pub(crate) async fn download_text_attachment(
        &self,
        path: &str,
        filename: &str,
        limit: usize,
    ) -> Result<Bytes, ClientError> {
        timeout(REQUEST_TIMEOUT, async {
            let response = self
                .http_request(Method::GET, path, None, "text/plain")
                .await?;
            if response.status() != StatusCode::OK {
                return Err(ClientError::HttpStatus(response.status().as_u16()));
            }
            let headers = response.headers();
            let mut kinds = headers.get_all(header::CONTENT_TYPE).iter();
            let kind = kinds.next().and_then(|value| value.to_str().ok());
            let mut dispositions = headers.get_all(header::CONTENT_DISPOSITION).iter();
            let disposition = dispositions.next().and_then(|value| value.to_str().ok());
            let quoted = format!("attachment; filename=\"{filename}\"");
            let unquoted = format!("attachment; filename={filename}");
            if !kind.is_some_and(|kind| {
                let mut parameters = kind.split(';');
                parameters
                    .next()
                    .is_some_and(|value| value.trim().eq_ignore_ascii_case("text/plain"))
                    && parameters
                        .next()
                        .is_none_or(|value| value.trim().eq_ignore_ascii_case("charset=utf-8"))
                    && parameters.next().is_none()
            }) || kinds.next().is_some()
                || !disposition.is_some_and(|value| value == quoted || value == unquoted)
                || dispositions.next().is_some()
                || headers.contains_key(header::CONTENT_ENCODING)
            {
                return Err(ClientError::Protocol("unexpected text attachment response"));
            }
            // 即使服务未提供 Content-Length，也在收集分块正文时执行上限。
            body_with_limit(response, limit).await
        })
        .await
        .map_err(|_| ClientError::Timeout)?
    }

    pub(crate) async fn open_sse(&self, path: &str) -> Result<Incoming, ClientError> {
        self.open_sse_request(Method::GET, path, None).await
    }

    pub(crate) async fn open_post_sse(
        &self,
        path: &str,
        body: Option<Value>,
    ) -> Result<Incoming, ClientError> {
        self.open_sse_request(Method::POST, path, body).await
    }

    async fn open_sse_request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Incoming, ClientError> {
        let response = timeout(
            REQUEST_TIMEOUT,
            self.http_request(method, path, body, "text/event-stream"),
        )
        .await
        .map_err(|_| ClientError::Timeout)??;
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        if !kind.is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("text/event-stream"))
        }) {
            return Err(ClientError::Protocol(
                "SSE response has an unexpected Content-Type",
            ));
        }
        Ok(response.into_body())
    }

    pub(crate) async fn open_websocket(&self, path: &str) -> Result<Socket, ClientError> {
        let mut request = format!("ws://{}{path}", self.address)
            .into_client_request()
            .map_err(|_| ClientError::Protocol("invalid WebSocket request"))?;
        if let Some(value) = &self.authorization {
            request
                .headers_mut()
                .insert(header::AUTHORIZATION, value.clone());
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_EVENT_BYTES))
            .max_frame_size(Some(MAX_EVENT_BYTES));
        match timeout(
            REQUEST_TIMEOUT,
            connect_async_with_config(request, Some(config), false),
        )
        .await
        .map_err(|_| ClientError::Timeout)?
        {
            Ok((socket, _)) => Ok(socket),
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => Err(api_error(
                response.status(),
                response.body().as_deref().unwrap_or_default(),
            )),
            Err(error) => Err(ClientError::WebSocket(Box::new(error))),
        }
    }

    async fn http_request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        accept: &str,
    ) -> Result<Response<Incoming>, ClientError> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", self.address))
            .header(header::ACCEPT, accept);
        if let Some(value) = &self.authorization {
            request = request.header(header::AUTHORIZATION, value);
        }
        let body = if let Some(body) = body {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Bytes::from(body.to_string())
        } else {
            Bytes::new()
        };
        let request = request
            .body(Full::new(body))
            .map_err(|_| ClientError::Protocol("invalid HTTP request"))?;
        let response = self
            .http
            .request(request)
            .await
            .map_err(ClientError::Http)?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status();
        let body = limited_body(response).await?;
        Err(api_error(status, &body))
    }
}

async fn limited_body(response: Response<Incoming>) -> Result<Bytes, ClientError> {
    body_with_limit(response, MAX_RESPONSE_BYTES).await
}

async fn body_with_limit(response: Response<Incoming>, limit: usize) -> Result<Bytes, ClientError> {
    Limited::new(response.into_body(), limit)
        .collect()
        .await
        .map(|body| body.to_bytes())
        .map_err(|error| {
            if error.is::<http_body_util::LengthLimitError>() {
                ClientError::ResponseTooLarge
            } else {
                ClientError::Body(error)
            }
        })
}

fn api_error(status: StatusCode, body: &[u8]) -> ClientError {
    match serde_json::from_slice::<ProblemDetails>(body) {
        Ok(mut problem) => {
            // 使用 HTTP 状态行作为真实状态，兼容不同服务端的错误投影版本。
            problem.status = status.as_u16();
            ClientError::Api(Box::new(problem))
        }
        Err(_) => ClientError::HttpStatus(status.as_u16()),
    }
}
