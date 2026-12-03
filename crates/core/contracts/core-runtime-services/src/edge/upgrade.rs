//! Upgrade ownership port; cancellation and draining belong to the Edge producer.
use axum::{
    extract::{FromRequestParts, WebSocketUpgrade, ws::WebSocket},
    http::request::Parts,
    response::Response,
};
use futures_util::future::BoxFuture;
use std::{future::Future, sync::Arc};

pub trait UpgradeLifecycle: Send + Sync + 'static {
    fn run(&self, handler: BoxFuture<'static, ()>) -> BoxFuture<'static, ()>;
}
#[derive(Clone)]
pub struct UpgradeOwner(pub Arc<dyn UpgradeLifecycle>);
#[derive(Clone)]
pub struct ManagedUpgrade;

/// Use this extractor for WebSockets served by EdgeService so retirement owns
/// both the handler future and the original upgraded I/O.
pub struct ManagedWebSocketUpgrade {
    inner: WebSocketUpgrade,
    owner: Option<UpgradeOwner>,
}
impl<S: Send + Sync> FromRequestParts<S> for ManagedWebSocketUpgrade {
    type Rejection = <WebSocketUpgrade as FromRequestParts<S>>::Rejection;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let owner = parts.extensions.get::<UpgradeOwner>().cloned();
        Ok(Self {
            inner: WebSocketUpgrade::from_request_parts(parts, state).await?,
            owner,
        })
    }
}
impl ManagedWebSocketUpgrade {
    pub fn max_frame_size(mut self, value: usize) -> Self {
        self.inner = self.inner.max_frame_size(value);
        self
    }
    pub fn max_message_size(mut self, value: usize) -> Self {
        self.inner = self.inner.max_message_size(value);
        self
    }
    pub fn protocols<I>(mut self, values: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<std::borrow::Cow<'static, str>>,
    {
        self.inner = self.inner.protocols(values);
        self
    }
    pub fn on_upgrade<C, F>(self, callback: C) -> Response
    where
        C: FnOnce(WebSocket) -> F + Send + 'static,
        F: Future<Output = ()> + Send + 'static,
    {
        let managed = self.owner.is_some();
        let owner = self.owner;
        let mut response = self.inner.on_upgrade(move |socket| async move {
            let handler = Box::pin(callback(socket));
            match owner {
                Some(owner) => owner.0.run(handler).await,
                None => handler.await,
            }
        });
        if managed {
            response.extensions_mut().insert(ManagedUpgrade);
        }
        response
    }
}
