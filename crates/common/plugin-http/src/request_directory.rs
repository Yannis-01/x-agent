use crate::ApiError;
use axum::{
    extract::FromRequestParts,
    http::{Extensions, request::Parts},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// The host-resolved working directory for this HTTP request.
/// Plugins can request it as a handler argument.
#[derive(Clone, Debug)]
pub struct RequestDirectory(Arc<Path>);

#[derive(Clone)]
struct StartupDirectory(RequestDirectory);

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

    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

impl<S: Send + Sync> FromRequestParts<S> for RequestDirectory {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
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
