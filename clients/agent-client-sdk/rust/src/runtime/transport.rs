use super::SdkError;
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::{Request, Response};
use http_body_util::{BodyExt, Full, combinators::UnsyncBoxBody};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use std::sync::Arc;

pub type TransportError = Box<dyn std::error::Error + Send + Sync>;
pub type TransportBody = UnsyncBoxBody<Bytes, TransportError>;

/// HTTP transport used by both admission and ordinary API calls.
pub trait Transport: Send + Sync {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> BoxFuture<'_, Result<Response<TransportBody>, TransportError>>;
}

pub(super) struct HyperTransport(Client<HttpsConnector<HttpConnector>, Full<Bytes>>);

impl HyperTransport {
    pub(super) fn new(https: bool) -> Result<Self, SdkError> {
        let builder = HttpsConnectorBuilder::new();
        let provider = rustls::crypto::ring::default_provider();
        let connector = if https {
            builder
                .with_provider_and_native_roots(provider)
                .map_err(SdkError::TransportSetup)?
                .https_only()
                .enable_http1()
                .build()
        } else {
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
                .with_safe_default_protocol_versions()
                .map_err(|error| SdkError::TransportSetup(std::io::Error::other(error)))?
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth();
            builder
                .with_tls_config(config)
                .https_or_http()
                .enable_http1()
                .build()
        };
        Ok(Self(Client::builder(TokioExecutor::new()).build(connector)))
    }
}

impl Transport for HyperTransport {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> BoxFuture<'_, Result<Response<TransportBody>, TransportError>> {
        Box::pin(async move {
            let response = self.0.request(request.map(Full::new)).await?;
            Ok(response.map(|body| body.map_err(TransportError::from).boxed_unsync()))
        })
    }
}
