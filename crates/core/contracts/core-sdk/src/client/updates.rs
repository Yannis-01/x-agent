use super::Client;
use crate::{ClientError, sse::SseSubscription};
use http::{Method, StatusCode};
use serde_json::json;
use std::time::Duration;
use updates_and_operations_contracts::wire::{
    APPLY_FEATURE, ApplyRequest, CHECK_PATH, CHECK_VERSION_ACCESS_PATH, DOWNLOAD_PATH,
    DownloadRequest, INSTALL_PATH, InstallRequest, InstallResult, PREPARE_PATH, UpdateCheck,
    UpdateFrame, VersionAccessResponse,
};

const CHECK_TIMEOUT: Duration = Duration::from_secs(12);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(920);
// An update can make two complete attempts when the catalog supplies a legacy installer.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(1840);

/// A download or preparation stream ends after exactly one completion frame.
pub struct UpdateStream {
    events: SseSubscription,
    deadline: tokio::time::Instant,
    complete: bool,
}

impl UpdateStream {
    pub async fn next_frame(&mut self) -> Result<Option<UpdateFrame>, ClientError> {
        if self.complete {
            return Ok(None);
        }
        let frame = tokio::time::timeout_at(self.deadline, self.events.next_message())
            .await
            .map_err(|_| ClientError::Timeout)??
            .ok_or(ClientError::Protocol(
                "update stream closed without a completion frame",
            ))?;
        let frame = serde_json::from_slice(&frame.data).map_err(ClientError::Decode)?;
        self.complete = matches!(frame, UpdateFrame::Complete { .. });
        Ok(Some(frame))
    }
}

impl Client {
    pub async fn check_update(&self) -> Result<UpdateCheck, ClientError> {
        self.transport
            .json_with_timeout(Method::GET, CHECK_PATH, None, CHECK_TIMEOUT)
            .await
    }

    /// Ask the service to evaluate forced rules without querying the ordinary catalog.
    pub async fn check_forced_update(&self) -> Result<UpdateCheck, ClientError> {
        self.transport
            .json_with_timeout(
                Method::GET,
                &format!("{CHECK_PATH}?forceOnly=true"),
                None,
                CHECK_TIMEOUT,
            )
            .await
    }

    pub async fn check_version_access(&self) -> Result<VersionAccessResponse, ClientError> {
        self.transport
            .json(Method::GET, CHECK_VERSION_ACCESS_PATH, None)
            .await
    }

    pub async fn download_update(
        &self,
        request: &DownloadRequest,
    ) -> Result<UpdateStream, ClientError> {
        self.update_stream(DOWNLOAD_PATH, Some(json!(request)), DOWNLOAD_TIMEOUT)
            .await
    }

    pub async fn prepare_update(&self) -> Result<UpdateStream, ClientError> {
        self.update_stream(PREPARE_PATH, None, UPDATE_TIMEOUT).await
    }

    pub fn supports_apply_update(&self) -> bool {
        self.capabilities()
            .features
            .iter()
            .any(|feature| feature == APPLY_FEATURE)
    }

    /// Apply an offer ID returned by a check on this service.
    pub async fn apply_update(&self, request: &ApplyRequest) -> Result<UpdateStream, ClientError> {
        if !self.supports_apply_update() {
            return Err(ClientError::Protocol(
                "the service does not support confirmed update application",
            ));
        }
        self.update_stream(PREPARE_PATH, Some(json!(request)), UPDATE_TIMEOUT)
            .await
    }

    pub async fn install_update(
        &self,
        request: &InstallRequest,
    ) -> Result<InstallResult, ClientError> {
        self.transport
            .json_with_status(
                Method::POST,
                INSTALL_PATH,
                Some(json!(request)),
                UPDATE_TIMEOUT,
                Some(StatusCode::OK),
            )
            .await
    }

    async fn update_stream(
        &self,
        path: &str,
        body: Option<serde_json::Value>,
        timeout: Duration,
    ) -> Result<UpdateStream, ClientError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let incoming = self.transport.open_post_sse(path, body).await?;
        Ok(UpdateStream {
            events: SseSubscription::new(incoming),
            deadline,
            complete: false,
        })
    }
}
