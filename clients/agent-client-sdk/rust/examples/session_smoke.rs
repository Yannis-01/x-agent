//! 冒烟验证：用生成的 v1 客户端调用会话端点（列出、详情、消息、创建、删除）。

use codeagent_sdk::types::requests::session::SessionCreateRequest;
use codeagent_sdk::{ClientOptions, v1};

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
        let context = client.session_context(&first.id, None).await?;
        let context_json = serde_json::to_string(&context).unwrap_or_default();
        println!(
            "session_context: {}",
            &context_json[..context_json.len().min(200)]
        );
    }

    let body: SessionCreateRequest =
        serde_json::from_value(serde_json::json!({ "title": "sdk-smoke" }))?;
    let created = client.session_create(None, &body).await?;
    println!("session_create: {} {}", created.id, created.title);

    let deleted = client.session_delete(&created.id, None).await?;
    println!("session_delete: {deleted}");
    Ok(())
}
