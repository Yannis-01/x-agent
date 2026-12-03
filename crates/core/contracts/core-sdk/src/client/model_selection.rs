//! 查询模型目录并更新目标会话的选模。

use super::{Client, session_path};
use crate::{ClientError, transport::LoopbackTransport};
use core_contracts::{ModelRef, SessionId};
use core_wire::{
    ModelReference, ProviderConfigProvidersResult, SelectSessionModelRequest,
    SessionModelSelection, SessionModelSelectionResponse,
};
use http::Method;
use serde_json::json;
use std::net::SocketAddr;

/// Model catalog access with a token scoped to providers:read.
pub struct ModelCatalogClient {
    transport: LoopbackTransport,
}

impl ModelCatalogClient {
    pub fn from_token(address: SocketAddr, token: &str) -> Result<Self, ClientError> {
        Ok(Self {
            transport: LoopbackTransport::new(address, Some(token))?,
        })
    }

    pub async fn list_model_providers(&self) -> Result<ProviderConfigProvidersResult, ClientError> {
        list_model_providers(&self.transport).await
    }
}

async fn list_model_providers(
    transport: &LoopbackTransport,
) -> Result<ProviderConfigProvidersResult, ClientError> {
    transport
        .json(Method::GET, "/api/v2/config/providers", None)
        .await
}

impl Client {
    /// 读取当前凭据可见的 Provider 和模型。
    pub async fn list_model_providers(&self) -> Result<ProviderConfigProvidersResult, ClientError> {
        list_model_providers(&self.transport).await
    }

    /// 设置目标会话的模型，并核对服务已保存的选择。
    pub async fn select_session_model(
        &self,
        session: &SessionId,
        model: &ModelRef,
    ) -> Result<ModelRef, ClientError> {
        let saved = self
            .write_session_model(
                session,
                SessionModelSelection::Fixed {
                    model: ModelReference {
                        provider_id: model.provider_id.clone(),
                        model_id: model.model_id.clone(),
                    },
                },
            )
            .await?;
        if &saved != model {
            return Err(ClientError::Protocol(
                "session model selection receipt does not match the command",
            ));
        }
        Ok(saved)
    }

    /// 恢复会话至当前个人默认；未配置时使用该会话可用的部署默认。
    pub async fn restore_session_default_model(
        &self,
        session: &SessionId,
    ) -> Result<ModelRef, ClientError> {
        self.write_session_model(session, SessionModelSelection::Default)
            .await
    }

    async fn write_session_model(
        &self,
        session: &SessionId,
        selection: SessionModelSelection,
    ) -> Result<ModelRef, ClientError> {
        if matches!(session.as_str(), "." | "..") {
            return Err(ClientError::Protocol("invalid Session ID"));
        }
        let path = session_path(session, "/model")?;
        let reply: SessionModelSelectionResponse = self
            .transport
            .json(
                Method::PUT,
                &path,
                Some(json!(SelectSessionModelRequest { selection })),
            )
            .await?;
        Ok(ModelRef {
            provider_id: reply.model_selection.provider_id,
            model_id: reply.model_selection.model_id,
        })
    }
}
