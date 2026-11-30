use agent_plugin_http::{ApiError, ApiErrorCode, RequestDirectory};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode, Uri},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub(super) struct SkipRequestDirectory;

pub(crate) async fn resolve(
    State(startup_directory): State<Option<Arc<Path>>>,
    mut request: Request,
    next: Next,
) -> Response {
    if request.extensions().get::<SkipRequestDirectory>().is_some() {
        return next.run(request).await;
    }
    match resolve_directory(
        startup_directory.as_deref(),
        request.uri(),
        request.headers(),
    )
    .await
    {
        Ok(directory) => {
            RequestDirectory::insert(request.extensions_mut(), directory, startup_directory);
            next.run(request).await
        }
        Err(error) => error
            .with_request_path(request.uri().path())
            .into_response(),
    }
}

async fn resolve_directory(
    base: Option<&Path>,
    uri: &Uri,
    headers: &HeaderMap,
) -> Result<Option<PathBuf>, ApiError> {
    if let Some(query) = uri.query() {
        for pair in query.split('&') {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let name = name.replace('+', " ");
            if percent_encoding::percent_decode_str(&name)
                .decode_utf8()
                .as_deref()
                == Ok("directory")
            {
                let value = value.replace('+', " ");
                let directory = percent_encoding::percent_decode_str(&value)
                    .decode_utf8()
                    .map_err(|_| invalid_directory())?;
                return normalize(&directory, base).await.map(Some);
            }
        }
    }

    // Resolve ?workspace= through WorkspaceService once that service is available.

    if let Some(value) = headers
        .get("x-codeagent-directory")
        .or_else(|| headers.get("x-opencode-directory"))
    {
        let directory = value.to_str().map_err(|_| invalid_directory())?;
        let decoded = if valid_percent_encoding(directory) {
            percent_encoding::percent_decode_str(directory)
                .decode_utf8()
                .unwrap_or_else(|_| directory.into())
        } else {
            directory.into()
        };
        return normalize(&decoded, base).await.map(Some);
    }

    // Resolve the session's cwd here once a session directory service is available.
    Ok(None)
}

fn valid_percent_encoding(value: &str) -> bool {
    value.match_indices('%').all(|(index, _)| {
        value
            .as_bytes()
            .get(index + 1..index + 3)
            .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
    })
}

async fn normalize(directory: &str, base: Option<&Path>) -> Result<PathBuf, ApiError> {
    let path = Path::new(directory);
    if directory.contains('\0')
        || directory.encode_utf16().count() > 4096
        || path
            .components()
            .any(|component| component == Component::ParentDir)
        || (!path.is_absolute()
            && (path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_)))))
    {
        return Err(invalid_directory());
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.ok_or_else(|| ApiError::internal("Service startup directory is unavailable"))?
            .join(path)
    };
    let normalized: PathBuf = absolute.components().collect();
    #[cfg(windows)]
    {
        use std::path::Prefix;
        if !matches!(
            normalized.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        ) {
            return Err(invalid_directory());
        }
        if let Ok(actual) = tokio::fs::canonicalize(&normalized).await {
            return Ok(actual);
        }
    }
    Ok(normalized)
}

fn invalid_directory() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        ApiErrorCode::InvalidRequest,
        "Invalid working directory",
    )
    .unwrap_or_else(|_| ApiError::internal("Could not construct working directory error"))
}
