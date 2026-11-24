//! 隔离插件回调及其 panic 载荷中的用户析构器。

use std::{
    any::Any,
    panic::{AssertUnwindSafe, catch_unwind},
};

pub(crate) struct Panicked;

pub(crate) fn run<T>(operation: impl FnOnce() -> T) -> Result<T, Panicked> {
    catch_unwind(AssertUnwindSafe(operation)).map_err(|payload| {
        discard(payload);
        Panicked
    })
}

pub(crate) fn discard(payload: Box<dyn Any + Send>) {
    // 载荷的析构可以再次 panic，继续析构第二个载荷可能反复进入故障边界。
    if let Err(second) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
        std::mem::forget(second);
    }
}
