use crate::ApiError;
use axum::{
    extract::FromRequestParts,
    http::{Extensions, request::Parts},
};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
};

/// The host-resolved working directory for this HTTP request.
/// Plugins can request it as a handler argument.
#[derive(Clone, Debug)]
pub struct RequestDirectory(Arc<Path>);

#[derive(Clone)]
struct StartupDirectory(RequestDirectory);

type DirectoryFuture = Pin<Box<dyn Future<Output = Result<PathBuf, ApiError>> + Send>>;
#[derive(Clone)]
struct DirectoryResolver(Arc<dyn Fn(&Parts) -> DirectoryFuture + Send + Sync>);

impl RequestDirectory {
    #[doc(hidden)]
    pub fn insert(
        extensions: &mut Extensions,
        resolved: Option<PathBuf>,
        startup: Option<Arc<Path>>,
    ) {
        if let Some(path) = resolved {
            extensions.insert(Self(path.into()));
        } else if let Some(path) = startup {
            extensions.insert(StartupDirectory(Self(path)));
        }
    }

    #[doc(hidden)]
    pub fn insert_resolver(
        extensions: &mut Extensions,
        resolve: impl Fn(&Parts) -> DirectoryFuture + Send + Sync + 'static,
    ) {
        extensions.insert(DirectoryResolver(Arc::new(resolve)));
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

impl<S: Send + Sync> FromRequestParts<S> for RequestDirectory {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        if let Some(resolver) = parts.extensions.get::<DirectoryResolver>() {
            let resolved = (resolver.0)(parts).await?;
            let directory = Self(resolved.into());
            parts.extensions.remove::<DirectoryResolver>();
            parts.extensions.insert(directory.clone());
            return Ok(directory);
        }
        parts
            .extensions
            .get::<Self>()
            .or_else(|| {
                parts
                    .extensions
                    .get::<StartupDirectory>()
                    .map(|entry| &entry.0)
            })
            .cloned()
            .ok_or_else(|| ApiError::internal("Request working directory is unavailable"))
    }
}
