use super::ensure_utf8;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header::CONTENT_TYPE},
    middleware,
    response::Response,
    routing::get,
};
use tower::ServiceExt;

#[tokio::test]
async fn adds_utf8_only_to_json_without_charset() {
    for (status, before, expected) in [
        (
            StatusCode::OK,
            Some("application/json"),
            Some("application/json; charset=utf-8"),
        ),
        (
            StatusCode::BAD_REQUEST,
            Some("Application/JSON; profile=example"),
            Some("Application/JSON; profile=example; charset=utf-8"),
        ),
        (
            StatusCode::OK,
            Some("application/json; Charset=UTF-8"),
            Some("application/json; Charset=UTF-8"),
        ),
        (
            StatusCode::OK,
            Some("text/event-stream"),
            Some("text/event-stream"),
        ),
        (StatusCode::NO_CONTENT, None, None),
    ] {
        let body = if status == StatusCode::NO_CONTENT {
            ""
        } else {
            "payload"
        };
        let app = Router::new()
            .route(
                "/",
                get(move || async move {
                    let mut response = Response::builder().status(status);
                    if let Some(before) = before {
                        response = response.header(CONTENT_TYPE, before);
                    }
                    response.body(Body::from(body)).unwrap()
                }),
            )
            .layer(middleware::from_fn(ensure_utf8));
        let response = app.oneshot(Request::new(Body::empty())).await.unwrap();

        assert_eq!(response.status(), status);
        assert_eq!(
            response
                .headers()
                .get(CONTENT_TYPE)
                .map(|value| value.to_str().unwrap()),
            expected
        );
        assert_eq!(to_bytes(response.into_body(), 128).await.unwrap(), body);
    }
}
