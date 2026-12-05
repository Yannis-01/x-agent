//! 冒烟验证：v1/v2 summarize 两个端点都能被 Rust SDK 调用。
//!
//! 需要 `CODEAGENT_BASE_URL`、`CODEAGENT_TOKEN`、`SESSION_ID`。

use codeagent_sdk::types::requests::session::SessionSummarizeRequest;
use codeagent_sdk::{ClientOptions, v1, v2};

fn options() -> ClientOptions {
    ClientOptions {
        base_url: std::env::var("CODEAGENT_BASE_URL").expect("CODEAGENT_BASE_URL"),
        auth_token: Some(std::env::var("CODEAGENT_TOKEN").expect("CODEAGENT_TOKEN")),
        directory: None,
        app_id: "summarize-smoke".to_string(),
        api_key: "summarize-smoke".to_string(),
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
    let session_id = std::env::var("SESSION_ID").expect("SESSION_ID");
    let body = SessionSummarizeRequest {
        provider_id: "volc-test".to_string(),
        model_id: "zhipu/glm-5.4".to_string(),
        auto: None,
        custom_instructions: None,
        message_id: None,
        direction: None,
    };

    let client = v1::create_code_agent_client_data(options()).await?;
    let accepted = client.session_summarize(&session_id, None, &body).await?;
    println!("v1 accepted: {accepted:?}");

    let client = v2::create_code_agent_client_data(options()).await?;
    let response = client.session_summarize(&session_id, None, &body).await?;
    println!(
        "v2 result: {:?}, summary: {:?}",
        response.result, response.summary_text
    );
    Ok(())
}
