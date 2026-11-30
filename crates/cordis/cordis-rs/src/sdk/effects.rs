//! Acquisition helpers composed from public scope and cleanup operations.
use crate::{EffectHandle, GenerationClosed, PluginRunContext, ResourceGroup};
use futures_util::{FutureExt, Stream, StreamExt};
use std::{error::Error, future::Future, sync::Arc};
use tokio::sync::oneshot;
type CleanupError = Box<dyn Error + Send + Sync>;
#[derive(Debug, thiserror::Error)]
pub enum AcquireError<E: Error + Send + Sync + 'static> {
    #[error(transparent)]
    Closed(#[from] GenerationClosed),
    #[error("effect setup failed: {0}")]
    Setup(#[source] E),
    #[error("effect setup panicked")]
    Panicked,
    #[error("effect body failed: {0}")]
    Body(#[source] Arc<crate::CallbackError>),
}

pub trait ResourceGroupExt {
    fn acquire<F, D, Fut, E, C>(
        &self,
        label: impl Into<Arc<str>>,
        setup: F,
    ) -> Result<EffectHandle, AcquireError<E>>
    where
        F: FnOnce() -> Result<D, E>,
        D: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), C>> + Send + 'static,
        E: Error + Send + Sync + 'static,
        C: Into<CleanupError> + 'static;

    fn collect<I, F, D, Fut, E, C>(
        &self,
        label: &str,
        setups: I,
    ) -> Result<Vec<EffectHandle>, AcquireError<E>>
    where
        I: IntoIterator<Item = F>,
        F: FnOnce() -> Result<D, E>,
        D: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), C>> + Send + 'static,
        E: Error + Send + Sync + 'static,
        C: Into<CleanupError> + 'static;

    /// The returned future has no blanket Send promise; local streams are valid.
    fn collect_async<S, F, D, Fut, E, C>(
        &self,
        label: &str,
        setups: S,
    ) -> impl Future<Output = Result<Vec<EffectHandle>, AcquireError<E>>>
    where
        S: Stream<Item = F>,
        F: FnOnce() -> Result<D, E>,
        D: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), C>> + Send + 'static,
        E: Error + Send + Sync + 'static,
        C: Into<CleanupError> + 'static;
}
impl ResourceGroupExt for ResourceGroup {
    /// Run setup immediately, collecting its returned cleanup in this scope.
    /// A closing scope waits for setup to hand off its disposer before proceeding.
    fn acquire<F, D, Fut, E, C>(
        &self,
        label: impl Into<Arc<str>>,
        setup: F,
    ) -> Result<EffectHandle, AcquireError<E>>
    where
        F: FnOnce() -> Result<D, E>,
        D: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), C>> + Send + 'static,
        E: Error + Send + Sync + 'static,
        C: Into<CleanupError> + 'static,
    {
        let (send, receive) = oneshot::channel::<D>();
        let effect = self.defer(label, move || async move {
            if let Ok(cleanup) = receive.await {
                cleanup().await.map_err(Into::into)
            } else {
                Ok(())
            }
        })?;
        match crate::panic_boundary::run(setup) {
            Ok(Ok(cleanup)) => {
                let _ = send.send(cleanup);
                Ok(effect)
            }
            result => {
                drop(send);
                effect.request_dispose();
                match result {
                    Ok(Err(error)) => Err(AcquireError::Setup(error)),
                    Err(_) => Err(AcquireError::Panicked),
                    _ => unreachable!(),
                }
            }
        }
    }
    fn collect<I, F, D, Fut, E, C>(
        &self,
        label: &str,
        setups: I,
    ) -> Result<Vec<EffectHandle>, AcquireError<E>>
    where
        I: IntoIterator<Item = F>,
        F: FnOnce() -> Result<D, E>,
        D: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), C>> + Send + 'static,
        E: Error + Send + Sync + 'static,
        C: Into<CleanupError> + 'static,
    {
        setups
            .into_iter()
            .enumerate()
            .map(|(index, setup)| self.acquire(format!("{label}[{index}]"), setup))
            .collect()
    }
    async fn collect_async<S, F, D, Fut, E, C>(
        &self,
        label: &str,
        setups: S,
    ) -> Result<Vec<EffectHandle>, AcquireError<E>>
    where
        S: Stream<Item = F>,
        F: FnOnce() -> Result<D, E>,
        D: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), C>> + Send + 'static,
        E: Error + Send + Sync + 'static,
        C: Into<CleanupError> + 'static,
    {
        futures_util::pin_mut!(setups);
        let cancellation = self.cancellation();
        let mut effects = Vec::new();
        loop {
            let next = tokio::select! { biased;
                _ = cancellation.cancelled() => return Err(GenerationClosed.into()),
                next = setups.next() => next,
            };
            let Some(setup) = next else {
                return Ok(effects);
            };
            effects.push(self.acquire(format!("{label}[{}]", effects.len()), setup)?);
        }
    }
}
pub trait PluginRunContextExt {
    fn acquire<F, D, Fut, E, C>(
        &self,
        label: impl Into<Arc<str>>,
        setup: F,
    ) -> Result<ResourceGroup, AcquireError<E>>
    where
        F: FnOnce() -> Result<D, E>,
        D: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), C>> + Send + 'static,
        E: Error + Send + Sync + 'static,
        C: Into<CleanupError> + 'static;

    /// Setup may borrow caller-local state; cross-task Send is not assumed.
    fn acquire_async<F, Fut, E>(
        &self,
        label: impl Into<Arc<str>>,
        setup: F,
    ) -> impl Future<Output = Result<ResourceGroup, AcquireError<E>>>
    where
        F: FnOnce(ResourceGroup) -> Fut,
        Fut: Future<Output = Result<(), E>>,
        E: Error + Send + Sync + 'static;
}
impl PluginRunContextExt for PluginRunContext {
    fn acquire<F, D, Fut, E, C>(
        &self,
        label: impl Into<Arc<str>>,
        setup: F,
    ) -> Result<ResourceGroup, AcquireError<E>>
    where
        F: FnOnce() -> Result<D, E>,
        D: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), C>> + Send + 'static,
        E: Error + Send + Sync + 'static,
        C: Into<CleanupError> + 'static,
    {
        let scope = self.new_resource_group(label)?;
        let mut pending = PendingScope(Some(scope));
        pending
            .0
            .as_ref()
            .expect("pending setup")
            .acquire("setup", setup)?;
        Ok(pending.0.take().expect("setup delivered once"))
    }
    async fn acquire_async<F, Fut, E>(
        &self,
        label: impl Into<Arc<str>>,
        setup: F,
    ) -> Result<ResourceGroup, AcquireError<E>>
    where
        F: FnOnce(ResourceGroup) -> Fut,
        Fut: Future<Output = Result<(), E>>,
        E: Error + Send + Sync + 'static,
    {
        let scope = self.new_resource_group(label)?;
        let mut pending = PendingScope(Some(scope.clone()));
        let result = {
            let setup = std::panic::AssertUnwindSafe(async { setup(scope).await }).catch_unwind();
            tokio::pin!(setup);
            tokio::select! { biased;
                _ = self.cancelled() => return Err(GenerationClosed.into()),
                result = &mut setup => result,
            }
        };
        match result {
            Ok(Ok(())) => Ok(pending.0.take().expect("setup delivered once")),
            Ok(Err(error)) => Err(AcquireError::Setup(error)),
            Err(payload) => {
                crate::panic_boundary::discard(payload);
                Err(AcquireError::Panicked)
            }
        }
    }
}
struct PendingScope(Option<ResourceGroup>);
impl Drop for PendingScope {
    fn drop(&mut self) {
        if let Some(scope) = self.0.take() {
            scope.request_close();
        }
    }
}
