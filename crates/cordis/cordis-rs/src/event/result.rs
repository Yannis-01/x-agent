//! The Rust representation of a synchronous bail value or a returned Promise.
use super::DispatchError;
use std::{fmt, future::IntoFuture, pin::Pin};

type Promise<T> = Pin<Box<dyn Future<Output = Result<Option<T>, DispatchError>> + Send>>;

/// An async callback's Promise stops bail immediately, even if it later resolves
/// to false/None. Awaiting it never resumes the remaining listener list.
pub enum BailResult<T> {
    Value(Option<T>),
    Promise(Promise<T>),
}

impl<T> BailResult<T> {
    pub fn is_promise(&self) -> bool {
        matches!(self, Self::Promise(_))
    }

    /// Extract a synchronous result without discarding an asynchronous one.
    pub fn into_value(self) -> Result<Option<T>, Self> {
        match self {
            Self::Value(value) => Ok(value),
            promise => Err(promise),
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for BailResult<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value(value) => f.debug_tuple("Value").field(value).finish(),
            Self::Promise(_) => f.write_str("Promise(..)"),
        }
    }
}

impl<T: Send + 'static> IntoFuture for BailResult<T> {
    type Output = Result<Option<T>, DispatchError>;
    type IntoFuture = Promise<T>;

    fn into_future(self) -> Self::IntoFuture {
        match self {
            Self::Value(value) => Box::pin(async move {
                crate::microtask::checkpoint().await;
                Ok(value)
            }),
            Self::Promise(promise) => promise,
        }
    }
}
