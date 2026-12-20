use agent_plugin_http::{Json, Path, Query};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    routing::post,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tower::Service;

#[derive(Deserialize)]
struct Item {
    hours: u32,
}

#[derive(Deserialize)]
struct Batch {
    items: Vec<Item>,
}

#[derive(Deserialize)]
struct Page {
    limit: u32,
}

#[derive(Deserialize)]
struct Project {
    project: u32,
}

#[derive(Deserialize)]
enum Mode {
    Read,
    Write,
}

#[derive(Deserialize)]
struct Settings {
    mode: Mode,
}

async fn submit(
    Path((project, id)): Path<(u32, u32)>,
    Query(page): Query<Page>,
    Json(batch): Json<Batch>,
) -> Json<u32> {
    Json(project + id + page.limit + batch.items.iter().map(|item| item.hours).sum::<u32>())
}

async fn send(path: &str, body: &str, status: StatusCode) -> Value {
    let mut app = Router::new()
        .route("/api/v2/demo/{project}/{id}", post(submit))
        .route("/api/v2/demo/{project}", post(|_: Path<u32>| async {}))
        .route(
            "/api/v2/demo/named/{project}",
            post(|Path(p): Path<Project>| async move { Json(p.project) }),
        )
        .route(
            "/api/v2/demo/optional",
            post(|_: Option<Json<Item>>| async {}),
        )
        .route(
            "/api/v2/demo/settings",
            post(|Json(settings): Json<Settings>| async move {
                Json(matches!(settings.mode, Mode::Write))
            }),
        );
    let request = Request::post(format!("/api/v2/demo/{path}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let response = app.call(request).await.unwrap();
    assert_eq!(response.status(), status);
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn unknown_enum_values_are_not_echoed() {
    assert_eq!(
        rejected(
            "settings",
            r#"{"mode":"SECRET"}"#,
            "Invalid JSON request body"
        )
        .await,
        json!({"location":"body","field":"mode","reason":"invalid_value"})
    );
}

#[tokio::test]
async fn media_type_and_size_errors_keep_their_status_and_code() {
    use axum::extract::DefaultBodyLimit;

    let mut app = Router::new()
        .route("/", post(|_: Json<Item>| async {}))
        .layer(DefaultBodyLimit::max(4));
    for (mime, status, code) in [
        (
            "text/plain",
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "http.unsupported_media_type",
        ),
        (
            "application/json",
            StatusCode::PAYLOAD_TOO_LARGE,
            "http.payload_too_large",
        ),
    ] {
        let request = Request::post("/")
            .header("content-type", mime)
            .body(Body::from("SECRET"))
            .unwrap();
        let response = app.call(request).await.unwrap();
        assert_eq!(response.status(), status);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["error"]["error_code"], code);
        assert!(!value.to_string().contains("SECRET"));
    }
}

async fn rejected(path: &str, body: &str, message: &str) -> Value {
    let response = send(path, body, StatusCode::BAD_REQUEST).await;
    assert!(!response.to_string().contains("SECRET"));
    let error = &response["error"];
    assert_eq!(error["code"], "invalid_request");
    assert_eq!(error["error_code"], "demo.invalid_request");
    assert_eq!(error["message"], message);
    error["details"].clone()
}

#[tokio::test]
async fn path_errors_name_the_capture_instead_of_its_value() {
    for (path, field) in [
        ("SECRET", "project"),
        ("named/SECRET", "project"),
        ("7/SECRET", "id"),
    ] {
        assert_eq!(
            rejected(path, "", "Invalid path parameters").await,
            json!({"location":"path","field":field,"reason":"invalid_type","expected":"u32"})
        );
    }
}

#[tokio::test]
async fn query_errors_identify_invalid_and_missing_fields() {
    for (path, reason) in [
        ("7/8?limit=SECRET", "invalid_value"),
        ("7/8", "missing_field"),
    ] {
        assert_eq!(
            rejected(path, "", "Invalid query parameters").await,
            json!({"location":"query","field":"limit","reason":reason})
        );
    }
}

#[tokio::test]
async fn json_errors_locate_nested_fields_and_preserve_syntax_errors() {
    let path = "7/8?limit=2";
    let message = "Invalid JSON request body";
    assert_eq!(
        rejected(
            path,
            r#"{"items":[{"hours":1},{"hours":"SECRET"}]}"#,
            message
        )
        .await,
        json!({"location":"body","field":"items[1].hours","reason":"invalid_type","expected":"u32"})
    );
    assert_eq!(
        rejected(path, r#"{"items":[{}]}"#, message).await,
        json!({"location":"body","field":"items[0].hours","reason":"missing_field"})
    );
    assert_eq!(
        rejected("optional", "{}", message).await,
        json!({"location":"body","field":"hours","reason":"missing_field"})
    );
    assert_eq!(
        rejected(path, "{", message).await,
        json!({"location":"body","reason":"invalid_json"})
    );
    assert_eq!(
        send(path, r#"{"items":[{"hours":3}]}"#, StatusCode::OK).await,
        json!(20)
    );
}
