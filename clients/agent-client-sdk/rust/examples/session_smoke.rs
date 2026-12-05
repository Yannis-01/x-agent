//! 冒烟验证：用生成的 v1 客户端调用会话端点（含创建与删除）。

use codeagent_sdk::{ClientOptions, v1};
use http_body_util::BodyExt;
use serde_json::json;

fn options() -> ClientOptions {
    ClientOptions {
        base_url: "http://127.0.0.1:8765".to_string(),
        auth_token: Some("1234".to_string()),
        directory: None,
        app_id: "smoke".to_string(),
        api_key: "smoke".to_string(),
        throw_on_error: true,
        timeout: None,
        fetch: None,
        interceptors: Default::default(),
        request_validator: None,
        response_validator: None,
        response_transformer: None,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let client = v1::create_code_agent_client_data(options()).await?;
    let sessions = client.session_list(None).await?;
    println!("session_list: {} sessions", sessions.len());
    if let Some(first) = sessions.first() {
        println!("first: {} {}", first.id, first.title);
        let detail = client.session_get(&first.id, None).await?;
        println!("session_get: {} {}", detail.id, detail.title);
        let messages = client.session_messages(&first.id, None).await?;
        println!("session_messages: {} messages", messages.data.len());
    }

    // 创建：SDK 没有 session.create 契约，用通用请求通道按端点创建。
    let fetch = v1::create_code_agent_client_fetch(options()).await?;
    let response = fetch
        .request(
            http::Method::POST,
            "/session",
            None,
            Some(&json!({ "title": "sdk-smoke" })),
            None,
        )
        .await?;
    let bytes = response.into_body().collect().await?.to_bytes();
    println!(
        "session_create raw: {}",
        String::from_utf8_lossy(&bytes)
    );
    let created: serde_json::Value = serde_json::from_slice(&bytes)?;
    let created_id = created["id"].as_str().unwrap_or_default().to_string();
    println!("session_create: {created_id} title={}", created["title"]);

    let deleted = client.session_delete(&created_id, None).await?;
    println!("session_delete: {deleted}");
    Ok(())
}
