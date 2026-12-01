//! 单个代次内按登记顺序执行的更新控制。

use super::{FiberId, LifecycleError, in_fiber};
use crate::{panic_boundary, plugin::BoxError};
use futures_util::{FutureExt, future::BoxFuture};
use std::{
    collections::BTreeMap,
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Debug, Clone)]
pub struct UpdatePreview {
    pub fiber_id: FiberId,
    pub config_revision: u64,
    pub candidate_config_revision: u64,
    pub(crate) previous_input: Arc<dyn std::any::Any + Send + Sync>,
    pub(crate) candidate_input: Arc<dyn std::any::Any + Send + Sync>,
    pub(crate) plugin_type: std::any::TypeId,
}

impl UpdatePreview {
    pub fn previous<P: crate::Plugin>(&self) -> Option<Arc<P::Input>> {
        if self.plugin_type != std::any::TypeId::of::<P>() {
            return None;
        }
        self.previous_input.clone().downcast().ok()
    }
    pub fn candidate<P: crate::Plugin>(&self) -> Option<Arc<P::Input>> {
        if self.plugin_type != std::any::TypeId::of::<P>() {
            return None;
        }
        self.candidate_input.clone().downcast().ok()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UpdateDecision {
    Restart,
    Keep,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfigReadError {
    #[error("configuration context is inactive")]
    Inactive,
    #[error("configuration belongs to another plugin type")]
    WrongPlugin,
}

pub struct ConfigSnapshot<T> {
    pub revision: u64,
    pub input: Arc<T>,
}

/// Stable typed reference to committed prepared input, without retaining its Fiber.
pub struct ConfigRef<P: crate::Plugin> {
    fiber: std::sync::Weak<super::Fiber>,
    generation: std::sync::Weak<crate::effect::Generation>,
    marker: std::marker::PhantomData<fn() -> P>,
}
impl<P: crate::Plugin> Clone for ConfigRef<P> {
    fn clone(&self) -> Self {
        Self {
            fiber: self.fiber.clone(),
            generation: self.generation.clone(),
            marker: std::marker::PhantomData,
        }
    }
}
impl<P: crate::Plugin> ConfigRef<P> {
    pub(crate) fn new(
        fiber: &Arc<super::Fiber>,
        generation: &Arc<crate::effect::Generation>,
    ) -> Self {
        Self {
            fiber: Arc::downgrade(fiber),
            generation: Arc::downgrade(generation),
            marker: std::marker::PhantomData,
        }
    }
    pub fn snapshot(&self) -> Result<ConfigSnapshot<P::Input>, ConfigReadError> {
        let generation = self.generation.upgrade().ok_or(ConfigReadError::Inactive)?;
        let fiber = self.fiber.upgrade().ok_or(ConfigReadError::Inactive)?;
        let control = fiber.control.lock().unwrap();
        if generation.is_closed()
            || !control
                .generation
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &generation))
        {
            return Err(ConfigReadError::Inactive);
        }
        let payload = control.payload.as_ref().ok_or(ConfigReadError::Inactive)?;
        if !payload.is::<P>() {
            return Err(ConfigReadError::WrongPlugin);
        }
        let input = payload
            .input::<P::Input>()
            .ok_or(ConfigReadError::WrongPlugin)?;
        Ok(ConfigSnapshot {
            revision: control.config_revision,
            input,
        })
    }
}

pub(crate) type UpdateControl =
    dyn Fn(UpdatePreview) -> BoxFuture<'static, Result<UpdateDecision, BoxError>> + Send + Sync;

#[derive(Default)]
pub(crate) struct UpdateControls {
    next: AtomicU64,
    callbacks: Mutex<BTreeMap<u64, Arc<UpdateControl>>>,
}

impl UpdateControls {
    pub(crate) fn insert(&self, callback: Arc<UpdateControl>) -> u64 {
        let mut callbacks = self.callbacks.lock().unwrap();
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        callbacks.insert(id, callback);
        id
    }

    pub(crate) fn remove(&self, id: u64) -> Option<Arc<UpdateControl>> {
        self.callbacks.lock().unwrap().remove(&id)
    }

    pub(super) async fn review(
        &self,
        preview: UpdatePreview,
    ) -> Result<UpdateDecision, LifecycleError> {
        let callbacks: Vec<_> = self.callbacks.lock().unwrap().values().cloned().collect();
        let mut decision = UpdateDecision::Restart;
        // 控制回调在锁外运行，并继承当前 Fiber 的等待限制。
        for callback in callbacks {
            let result = in_fiber(
                preview.fiber_id,
                AssertUnwindSafe(async { callback(preview.clone()).await }).catch_unwind(),
            )
            .await
            .map_err(|payload| {
                panic_boundary::discard(payload);
                LifecycleError::UpdatePanicked
            })?;
            if result.map_err(LifecycleError::UpdateDenied)? == UpdateDecision::Keep {
                decision = UpdateDecision::Keep;
            }
        }
        Ok(decision)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/lifecycle/controls.rs"]
mod tests;
