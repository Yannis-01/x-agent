use super::*;
use axum::{
    extract::{OriginalUri, Path},
    http::{HeaderMap, header},
    routing::put,
};
use core_contracts::ModelRef;
use serde_json::Value;

#[tokio::test]
async fn model_selection_uses_the_catalog_and_targets_the_exact_session() {
    let routes = Router::new()
        .route(
            "/api/v2/config/providers",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers[header::AUTHORIZATION], "Bearer model-client");
                Json(json!({
                    "providers": [
                        {"id": "deepseek", "name": "DeepSeek", "env": [], "options": {}, "models": {"same-model": {}}},
                        {"id": "zhipu", "name": "智谱 GLM", "env": [], "options": {}, "models": {"same-model": {}}}
                    ],
                    "default": {"deepseek": "same-model", "zhipu": "same-model"}
                }))
            }),
        )
        .route(
            "/api/v1/sessions/{id}/model",
            put(|Path(session): Path<String>, OriginalUri(uri): OriginalUri,
                 headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(session, "session/选模");
                assert_eq!(uri.path(), "/api/v1/sessions/session%2F%E9%80%89%E6%A8%A1/model");
                assert_eq!(headers[header::AUTHORIZATION], "Bearer model-client");
                let model = json!({"provider_id": "zhipu", "model_id": "same-model"});
                assert_eq!(body, json!({"selection": {"kind": "fixed", "model": model}}));
                Json(json!({"model_selection": model}))
            }),
        );
    let (address, task) = listen(routes).await;
    let client = Client::connect(address, Some("model-client"))
        .await
        .unwrap();
    let catalog = client.list_model_providers().await.unwrap();
    assert_eq!(catalog.providers.len(), 2);
    let selected = &catalog.providers[1];
    assert_eq!(selected.name, "智谱 GLM");
    assert!(selected.models.contains_key("same-model"));
    assert_eq!(catalog.default[&selected.id], "same-model");

    let model = ModelRef {
        provider_id: selected.id.clone(),
        model_id: catalog.default[&selected.id].clone(),
    };
    let result = client
        .select_session_model(&SessionId::from("session/选模"), &model)
        .await
        .unwrap();
    assert_eq!(result, model);
    task.abort();
}

#[tokio::test]
async fn model_selection_rejects_a_receipt_for_another_provider() {
    let (address, task) = listen(Router::new().route(
        "/api/v1/sessions/{id}/model",
        put(|| async {
            Json(json!({"model_selection": {"provider_id": "deepseek", "model_id": "same-model"}}))
        }),
    ))
    .await;
    let client = Client::connect(address, None).await.unwrap();
    let model = ModelRef {
        provider_id: "zhipu".into(),
        model_id: "same-model".into(),
    };
    assert!(matches!(
        client
            .select_session_model(&SessionId::from("session"), &model)
            .await,
        Err(ClientError::Protocol(
            "session model selection receipt does not match the command"
        ))
    ));
    assert!(matches!(
        client
            .select_session_model(&SessionId::from(".."), &model)
            .await,
        Err(ClientError::Protocol("invalid Session ID"))
    ));
    task.abort();
}
