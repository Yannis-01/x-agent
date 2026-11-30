//! Rust authoring conveniences, composed over the native runtime contract.
mod disposable;
mod effect_body;
mod effects;
#[cfg(feature = "environment")]
pub mod environment;
mod hot_swap;
mod plugin;
mod primitives;
mod reflection;
pub mod validation;
pub use disposable::{DisposableIter, DisposableList, ListDisposer};
pub use effect_body::Effect;
pub use effects::{AcquireError, PluginRunContextExt, ResourceGroupExt};

/// Normalize a cleanup closure or an explicit iterable effect body.
pub trait IntoEffect: Send + 'static {
    fn into_effect(self) -> Effect;
}
pub use hot_swap::{ServiceSlot, SlotChange, SlotStatus, SwapError};
pub use plugin::FunctionPlugin;
pub use primitives::PluginError;
pub use reflection::{
    Accessor, Property, PropertyContextExt, ReflectView, ReflectionError, ReflectionExt,
};

/// An explicit Ready-await boundary for Rust code that needs JS reaction order.
/// Inside a Cordis callback or Runtime::run, the continuation enters the runtime
/// FIFO immediately. Tokio's yield_now may defer waking until its task yields.
/// Native tasks outside that queue retain their executor's scheduling policy.
pub async fn yield_now() {
    crate::microtask::checkpoint().await;
}

/// Await a Rust future with a JS-style reaction for an immediately ready result.
/// A future that has returned Pending already resumes through its wake, so no
/// additional reaction is inserted. Arbitrary awaits inside that future remain
/// opaque; wrap those source expressions too when their order is significant.
pub async fn await_future<F: std::future::IntoFuture>(value: F) -> F::Output {
    let (output, pending) = {
        let mut future = std::pin::pin!(value.into_future());
        let mut pending = false;
        let output = std::future::poll_fn(|cx| {
            let result = future.as_mut().poll(cx);
            pending |= result.is_pending();
            result
        })
        .await;
        (output, pending)
    };
    if !pending {
        crate::microtask::checkpoint().await;
    }
    output
}
