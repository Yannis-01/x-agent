use axum::{
    extract::Request,
    http::{HeaderValue, StatusCode, header::CONTENT_TYPE},
    middleware::Next,
    response::Response,
};

pub(crate) async fn ensure_utf8(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    if response.status() != StatusCode::NO_CONTENT
        && let Some(content_type) = response.headers_mut().get_mut(CONTENT_TYPE)
        && let Ok(raw) = content_type.to_str()
        && let Ok(media_type) = raw.parse::<mime::Mime>()
        && media_type.essence_str() == "application/json"
        && media_type.get_param(mime::CHARSET).is_none()
        && let Ok(updated) = HeaderValue::from_str(&format!("{raw}; charset=utf-8"))
    {
        *content_type = updated;
    }
    response
}

#[cfg(test)]
#[path = "../../tests/unit/middleware/charset.rs"]
mod tests;
