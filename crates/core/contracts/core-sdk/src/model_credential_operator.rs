//! 模型密钥管理复用原生 Profile 凭据，确认对象只保存票据与命令绑定。

use crate::{ClientError, ProfileOperator, transport::REQUEST_TIMEOUT};
use agent_local_credentials::MAX_MODEL_CREDENTIAL_BYTES;
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::SocketAddr;
use zeroize::Zeroizing;

const STATUS: &str = "/api/v1/admin/model-credential";
const ROTATE: &str = "/api/v1/admin/model-credential/rotate";

#[derive(Deserialize, Serialize)]
pub struct ModelCredentialStatus {
    #[serde(deserialize_with = "Option::deserialize")]
    pub active_version: Option<String>,
}

#[derive(Clone)]
pub struct ModelCredentialCommand {
    pub request_id: String,
    pub idempotency_key: String,
    pub expected_version: Option<String>,
}

pub struct ModelCredentialConfirmation {
    address: SocketAddr,
    command: ModelCredentialCommand,
    token: Zeroizing<String>,
}

#[derive(Deserialize, Serialize)]
pub struct ModelCredentialReceipt {
    state: String,
    pub version: String,
}

#[derive(Deserialize)]
struct Preview {
    state: String,
    confirmation_token: String,
}

impl ProfileOperator {
    pub async fn model_credential_status(&self) -> Result<ModelCredentialStatus, ClientError> {
        let status: ModelCredentialStatus = self
            .0
            .json_with_status(
                Method::GET,
                STATUS,
                None,
                REQUEST_TIMEOUT,
                Some(StatusCode::OK),
            )
            .await
            .map_err(sanitized)?;
        if status
            .active_version
            .as_deref()
            .is_some_and(|version| !is_hex(version, 32))
        {
            return Err(ClientError::Protocol("invalid model credential version"));
        }
        Ok(status)
    }

    pub async fn prepare_model_credential(
        &self,
        command: &ModelCredentialCommand,
        credential: &str,
    ) -> Result<ModelCredentialConfirmation, ClientError> {
        command.validate()?;
        if credential.is_empty()
            || credential.len() > MAX_MODEL_CREDENTIAL_BYTES
            || !credential.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(ClientError::Protocol("invalid model credential"));
        }
        let mut body = command.payload();
        body["credential"] = json!(credential);
        let preview: Preview = self
            .0
            .json_with_status(
                Method::POST,
                ROTATE,
                Some(body),
                REQUEST_TIMEOUT,
                Some(StatusCode::ACCEPTED),
            )
            .await
            .map_err(sanitized)?;
        let token = Zeroizing::new(preview.confirmation_token);
        if preview.state != "confirmation_required" || !is_hex(&token, 64) {
            return Err(ClientError::Protocol(
                "invalid model credential confirmation",
            ));
        }
        Ok(ModelCredentialConfirmation {
            address: self.0.address(),
            command: command.clone(),
            token,
        })
    }

    pub async fn confirm_model_credential(
        &self,
        confirmation: &ModelCredentialConfirmation,
    ) -> Result<ModelCredentialReceipt, ClientError> {
        if confirmation.address != self.0.address() {
            return Err(ClientError::Protocol(
                "confirmation belongs to another local endpoint",
            ));
        }
        let mut body = confirmation.command.payload();
        body["confirmation_token"] = json!(confirmation.token.as_str());
        let result: ModelCredentialReceipt = self
            .0
            .json_with_status(
                Method::POST,
                ROTATE,
                Some(body),
                REQUEST_TIMEOUT,
                Some(StatusCode::ACCEPTED),
            )
            .await
            .map_err(sanitized)?;
        if result.state != "applied"
            || !is_hex(&result.version, 32)
            || confirmation.command.expected_version.as_deref() == Some(&result.version)
        {
            return Err(ClientError::Protocol("invalid model credential receipt"));
        }
        Ok(result)
    }
}

impl ModelCredentialCommand {
    fn validate(&self) -> Result<(), ClientError> {
        if [&self.request_id, &self.idempotency_key]
            .into_iter()
            .all(|key| {
                !key.is_empty()
                    && key.len() <= 128
                    && key.bytes().all(|byte| byte.is_ascii_graphic())
            })
            && self
                .expected_version
                .as_deref()
                .is_none_or(|value| is_hex(value, 32))
        {
            Ok(())
        } else {
            Err(ClientError::Protocol("invalid model credential command"))
        }
    }

    fn payload(&self) -> Value {
        json!({"request_id":self.request_id, "idempotency_key":self.idempotency_key,
            "expected_version":self.expected_version})
    }
}

fn sanitized(error: ClientError) -> ClientError {
    // 密钥操作的错误只暴露固定客户端类别和状态码。
    match error {
        ClientError::Api(problem) => ClientError::HttpStatus(problem.status),
        ClientError::HttpStatus(_)
        | ClientError::Timeout
        | ClientError::Http(_)
        | ClientError::Body(_) => error,
        _ => ClientError::Protocol("invalid model credential response"),
    }
}

fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}
