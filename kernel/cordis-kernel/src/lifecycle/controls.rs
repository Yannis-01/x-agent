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

#[derive(Debug, Clone, Copy)]
pub struct UpdatePreview {
    pub fiber_id: FiberId,
    pub config_revision: u64,
    pub candidate_config_revision: u64,
}

pub(crate) type UpdateControl =
    dyn Fn(UpdatePreview) -> BoxFuture<'static, Result<(), BoxError>> + Send + Sync;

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

    pub(super) async fn review(&self, preview: UpdatePreview) -> Result<(), LifecycleError> {
        let callbacks: Vec<_> = self.callbacks.lock().unwrap().values().cloned().collect();
        // 控制回调在锁外运行，并继承当前 Fiber 的等待限制。
        for callback in callbacks {
            let result = in_fiber(
                preview.fiber_id,
                AssertUnwindSafe(async { callback(preview).await }).catch_unwind(),
            )
            .await
            .map_err(|payload| {
                panic_boundary::discard(payload);
                LifecycleError::UpdatePanicked
            })?;
            result.map_err(LifecycleError::UpdateDenied)?;
        }
        Ok(())
    }
}
