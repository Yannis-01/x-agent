//! 进程内插件的观察订阅跟随所属代次。

use super::PluginRunContext;
use crate::{
    EffectHandle, GenerationClosed, ObservationCallbackError, ObservationFilter, ObservationRecord,
    effect::{Cleanup, RegistrationError},
};
use std::{
    convert::Infallible,
    future::Future,
    sync::{Arc, OnceLock},
};

impl PluginRunContext {
    pub fn observe<F, Fut>(
        &self,
        filter: ObservationFilter,
        observer: F,
    ) -> Result<EffectHandle, GenerationClosed>
    where
        F: Fn(Arc<ObservationRecord>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), ObservationCallbackError>> + Send + 'static,
    {
        let hub = &self.context.inner.observations;
        let resources = Arc::downgrade(&self.resources);
        let cancelled = self.cancellation();
        let subscription = Arc::new(OnceLock::<crate::ObservationSubscription>::new());
        let cleanup_subscription = subscription.clone();
        let cleanup: Cleanup = Box::new(move || {
            Box::pin(async move {
                if let Some(subscription) = cleanup_subscription.get() {
                    subscription.unsubscribe();
                }
                Ok(())
            })
        });
        match self.generation.register_with("observation", cleanup, || {
            let registration = hub.subscribe(filter, move |record| {
                // 观察可丢弃候选代次中的记录。锁释放后才调用插件代码。
                let active = resources
                    .upgrade()
                    .is_some_and(|state| state.lock().expect("generation resources").published);
                let future = (active && !cancelled.is_cancelled()).then(|| observer(record));
                async move {
                    match future {
                        Some(future) => future.await,
                        None => Ok(()),
                    }
                }
            });
            let _ = subscription.set(registration);
            Ok::<_, Infallible>(())
        }) {
            Ok(((), effect)) => Ok(effect),
            Err(RegistrationError::Closed(error)) => Err(error),
            Err(RegistrationError::Publish(error)) => match error {},
        }
    }
}
