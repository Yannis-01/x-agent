//! `context-prompt-optimize` 的 HTTP 端点：`POST /api/v2/global/optimize-prompt`。
//!
//! 验证路由归属（只挂 v2）、成功与超限的响应映射，以及空 `prompt` 的参数错误信封。假 HTTP 服务
//! 不监听端口，只保存插件注册的 Router；测试直接向 Router 发请求，模型目录仍是真实
//! `LlmRuntime` 加假 `ModelAdapter`（`support::fake_model`）。

use crate::support;

use std::sync::Arc;

use agent_plugin_http::Method;
use axum::body::Body;
use axum::http::Request;
use codeagent_plugin_session_management::plugin::codeagent::context_prompt_optimize::ContextPromptOptimizePlugin;
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{Context, InjectSpec, PluginRunContext, PreparedPlugin, Runtime};
use core_contracts::ModelRole;
use http_body_util::BodyExt;
use model_access_contracts::services::LlmRuntime;
use serde_json::{Value, json};
use tower::ServiceExt;

use self::support::fake_model::{ModelCallLog, Reply, fake_catalog, fake_model, recorded_calls};

/// 设计稿登记的唯一路径（`core-openapi` 的 v1 没有该路由）。
const PATH: &str = "/api/v2/global/optimize-prompt";

/// 挂载假模型目录、假 HTTP 服务与真实优化插件。
async fn mount(catalog: Arc<LlmRuntime>) -> (support::http::RecordedRoutes, Runtime) {
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let context = runtime.context();
    mount_catalog(&context, catalog).await;

    let routes = support::http::RecordedRoutes::default();
    context
        .plugin(
            support::http::FakeHttpPlugin {
                routes: routes.clone(),
            },
            (),
        )
        .await
        .unwrap();
    context
        .spawn(PreparedPlugin::prepare(ContextPromptOptimizePlugin, ()).unwrap())
        .await
        .unwrap();
    assert!(
        support::http::wait_for_routes(&routes, 1).await,
        "the optimize endpoint was not registered"
    );
    (routes, runtime)
}

/// 发布模型目录的假插件。
async fn mount_catalog(context: &Context, catalog: Arc<LlmRuntime>) {
    context
        .plugin(
            FunctionPlugin::new(
                "test.model-catalog",
                |run: PluginRunContext, catalog: Arc<Arc<LlmRuntime>>| async move {
                    run.provide((*catalog).clone())?;
                    Ok::<_, cordis_plugin_sdk::ResourceError>(())
                },
            )
            .inject(InjectSpec::none()),
            catalog,
        )
        .await
        .unwrap();
}

/// 向优化端点发一次 POST，返回状态码与响应体。
async fn call(routes: &support::http::RecordedRoutes, body: Value) -> (u16, Value) {
    let router = routes
        .router(Method::POST, PATH)
        .expect("the v2 optimize route was not registered");
    let request = Request::builder()
        .method(axum::http::Method::POST)
        .uri(PATH)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    // 非 JSON 的拒绝正文原样带出，便于定位失败原因。
    let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        Value::String(format!(
            "<non-JSON body: {}>",
            String::from_utf8_lossy(&bytes)
        ))
    });
    (status, value)
}

/// 只有一个 `small` 角色假模型的目录与调用记录。
fn catalog_with(reply: Reply) -> (Arc<LlmRuntime>, ModelCallLog) {
    let calls = ModelCallLog::default();
    let small = fake_model("small", ModelRole::Small, reply, &calls);
    (Arc::new(fake_catalog(std::slice::from_ref(&small))), calls)
}

#[tokio::test]
async fn the_optimize_endpoint_is_registered_for_v2_only() {
    let (catalog, _) = catalog_with(Reply::Text("unused"));
    let (routes, _runtime) = mount(catalog).await;
    assert_eq!(
        routes.len(),
        1,
        "只应注册一个路由（设计稿与 core-openapi 都没有 v1 入口）"
    );
    assert!(routes.router(Method::POST, PATH).is_some());
    assert!(
        routes
            .router(Method::POST, "/api/v1/global/optimize-prompt")
            .is_none(),
        "v1 没有该端点，不能注册"
    );
}

#[tokio::test]
async fn a_rewritten_prompt_is_ok_with_the_rewritten_text() {
    let (catalog, calls) = catalog_with(Reply::Text("请把这段说明改写得更具体"));
    let (routes, _runtime) = mount(catalog).await;

    let (status, body) = call(
        &routes,
        json!({"prompt": "把这段改清楚", "conversationContext": "user: 先看 README"}),
    )
    .await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"], "ok", "{body}");
    assert_eq!(body["text"], "请把这段说明改写得更具体", "{body}");
    assert!(
        body.get("message").is_none() || body["message"].is_null(),
        "成功分支不带 message：{body}"
    );
    assert_eq!(recorded_calls(&calls).len(), 1, "改写走一次小模型");
}

#[tokio::test]
async fn an_overlong_rewrite_returns_the_original_text_with_a_message() {
    // 默认 maxOutputChars 为 3000：3001 字符的改写结果超限。
    let long: &'static str = Box::leak("x".repeat(3_001).into_boxed_str());
    let (catalog, _) = catalog_with(Reply::Text(long));
    let (routes, _runtime) = mount(catalog).await;

    let prompt = "/fix make it shorter";
    let (status, body) = call(&routes, json!({"prompt": prompt})).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"], "error", "{body}");
    assert_eq!(
        body["text"], prompt,
        "仅超限分支带 text，且是原输入：{body}"
    );
    let message = body["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("length limit"),
        "超限文案应说明长度上限：{message}"
    );
}

#[tokio::test]
async fn an_empty_prompt_is_400_with_the_error_envelope() {
    let (catalog, calls) = catalog_with(Reply::Text("unused"));
    let (routes, _runtime) = mount(catalog).await;

    for body in [json!({"prompt": ""}), json!({"prompt": "   \n\t "})] {
        let (status, response) = call(&routes, body).await;
        assert_eq!(status, 400, "{response}");
        assert_eq!(response["error"]["code"], "invalid_request", "{response}");
        assert_eq!(
            response["error"]["error_code"], "global.optimize_prompt.invalid_request",
            "{response}"
        );
        assert!(response["error"]["message"].is_string(), "{response}");
    }
    // 缺 `prompt` 字段同样按参数错误拒绝（由 wire 反序列化拒绝，仍是 400 信封）。
    let (status, response) = call(&routes, json!({"conversationContext": "user: 继续"})).await;
    assert_eq!(status, 400, "{response}");
    assert_eq!(response["error"]["code"], "invalid_request", "{response}");

    assert!(recorded_calls(&calls).is_empty(), "空输入不得调用小模型");
}

#[tokio::test]
async fn a_model_failure_is_200_with_error_and_no_text() {
    let (catalog, _) = catalog_with(Reply::Fail);
    let (routes, _runtime) = mount(catalog).await;

    let (status, body) = call(&routes, json!({"prompt": "把这段改清楚"})).await;

    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"], "error", "{body}");
    assert!(
        body.get("text").is_none() || body["text"].is_null(),
        "小模型失败分支不带 text（调用方回退原输入）：{body}"
    );
    assert!(
        body["message"].is_string(),
        "失败分支必须给出可展示的错误说明：{body}"
    );
}
