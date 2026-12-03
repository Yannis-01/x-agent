//! 公共 API 命令、分页查询和快照续订。

mod branches;
mod credentials;
mod diagnostics;
mod manual_backup;
mod manual_health;
mod model_selection;
pub use model_selection::ModelCatalogClient;
mod notifications;
mod owner_approval;
mod plugins;
mod recovery_report;
mod runtime_approval;
mod session_artifacts;
mod session_catalog;
mod session_deletion;
mod session_export;
mod session_lifecycle;
mod updates;
pub use updates::UpdateStream;

pub use branches::{BranchId, CreateBranch, SessionBranch};
pub use diagnostics::{
    DiagnosticsExportCommand, DiagnosticsExportConfirmation, DiagnosticsExportReceipt,
};
pub use manual_backup::{BackupCommand, BackupConfirmation, BackupReport};
pub use manual_health::{
    HealthCheckSource, HealthCheckStatus, ManualHealthReport, PluginHealthCheck,
};
pub use notifications::{
    InboxNotification, NotificationAckReceipt, NotificationAcknowledgement, NotificationPage,
};
pub use owner_approval::PendingApproval;
pub use plugins::{
    InstalledPlugin, InstalledPluginManifest, PluginInstallReceipt, PluginInventory,
    PluginRejection, PluginRevocationView,
};
pub use recovery_report::{
    PluginRecoveryIssueEvidence, RecoveryIssueEvidence, RecoveryReport, RecoverySessionEvidence,
    RecoverySnapshotEvidence,
};
pub use runtime_approval::ApprovalRenewal;
pub use session_artifacts::{SessionArtifactEntry, SessionArtifactPage};
pub use session_catalog::{SessionCatalogEntry, SessionCatalogPage};
pub use session_deletion::SessionDeleteConfirmation;
pub use session_export::{SessionExportConfirmation, SessionExportReceipt};

use crate::{
    ApprovalBinding, ApprovalReceipt, Capabilities, ClientError, EventPage, EventSubscription,
    MessageOutput, RecoveryStatus, ResumedSubscription, ServiceStatus, SessionReceipt,
    SessionSnapshot, SubscriptionTransport, TurnReceipt,
    subscription::SubscriptionConnection,
    transport::{LoopbackTransport, REQUEST_TIMEOUT},
    wire::WirePage,
};
use core_contracts::{
    ApprovalDecision, ApprovalDecisionKind, CancelTurn, CreateSession, DEFAULT_EVENT_PAGE_SIZE,
    EventCursor, EventPageRequest, ResumeTurn, SessionId,
};
use http::{Method, StatusCode};
use serde::Serialize;
use serde_json::json;
use std::{fmt::Write, net::SocketAddr};

#[derive(Clone)]
pub struct Client {
    transport: LoopbackTransport,
    capabilities: Capabilities,
}

impl Client {
    pub async fn connect(
        address: SocketAddr,
        bearer_token: Option<&str>,
    ) -> Result<Self, ClientError> {
        let transport = LoopbackTransport::new(address, bearer_token)?;
        let capabilities: Capabilities = transport
            .json(Method::GET, "/api/v1/capabilities", None)
            .await?;
        if capabilities.protocol_version != "codeagent.v1" {
            return Err(ClientError::ProtocolVersion(capabilities.protocol_version));
        }
        Ok(Self {
            transport,
            capabilities,
        })
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    pub async fn service_status(&self) -> Result<ServiceStatus, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/status", None)
            .await
    }

    pub async fn recovery_status(&self) -> Result<RecoveryStatus, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/recovery", None)
            .await
    }

    pub async fn create_session(
        &self,
        input: &CreateSession,
    ) -> Result<SessionReceipt, ClientError> {
        input.validate().map_err(ClientError::InvalidCommand)?;
        self.transport
            .json(
                Method::POST,
                "/api/v1/sessions",
                Some(json!(core_wire::CreateSessionRequest {
                    session_id: None,
                    request_id: Some(input.request_id.to_string()),
                    idempotency_key: Some(input.idempotency_key.to_string()),
                    workspace_id: Some(input.workspace_id.to_string()),
                    title: Some(input.title.clone()),
                    config_profile: Some(input.config_profile.clone()),
                })),
            )
            .await
    }

    pub async fn cancel_turn(&self, input: &CancelTurn) -> Result<TurnReceipt, ClientError> {
        input.validate().map_err(ClientError::InvalidCommand)?;
        let path = format!("/api/v1/turns/{}/cancel", encode(input.turn_id.as_str()));
        self.transport
            .json(
                Method::POST,
                &path,
                Some(json!(core_wire::CancelTurnRequest {
                    request_id: input.request_id.to_string(),
                    idempotency_key: input.idempotency_key.to_string(),
                    reason: input.reason.clone(),
                    state_version: input.state_version,
                })),
            )
            .await
    }

    pub async fn resume_turn(&self, input: &ResumeTurn) -> Result<TurnReceipt, ClientError> {
        input.validate().map_err(ClientError::InvalidCommand)?;
        let path = format!("/api/v1/turns/{}/resume", encode(input.turn_id.as_str()));
        let receipt: TurnReceipt = self
            .transport
            .json_with_status(
                Method::POST,
                &path,
                Some(json!(core_wire::ResumeTurnRequest {
                    request_id: input.request_id.to_string(),
                    idempotency_key: input.idempotency_key.to_string(),
                    state_version: input.state_version,
                })),
                REQUEST_TIMEOUT,
                Some(StatusCode::ACCEPTED),
            )
            .await?;
        // 重放返回首次提交的版本，始终与原命令比较，不依赖最新 Turn 状态。
        if receipt.turn_id != input.turn_id.as_str()
            || receipt.state != "Running"
            || receipt.state_version <= input.state_version
        {
            return Err(ClientError::Protocol("invalid turn resume receipt"));
        }
        Ok(receipt)
    }

    pub async fn approve_action(
        &self,
        input: &ApprovalDecision,
        binding: &ApprovalBinding,
    ) -> Result<ApprovalReceipt, ClientError> {
        input.validate().map_err(ClientError::InvalidCommand)?;
        let path = format!(
            "/api/v1/approvals/{}/respond",
            encode(input.approval_id.as_str())
        );
        let decision = match input.decision {
            ApprovalDecisionKind::Approved => "approved",
            ApprovalDecisionKind::Denied => "denied",
            ApprovalDecisionKind::Cancelled => "cancelled",
        };
        #[derive(Serialize)]
        struct Command<'a> {
            request_id: &'a str,
            idempotency_key: &'a str,
            turn_state_version: i64,
            decision: &'a str,
            #[serde(flatten)]
            binding: &'a ApprovalBinding,
        }
        let result: ApprovalReceipt = self
            .transport
            .json(
                Method::POST,
                &path,
                Some(json!(Command {
                    request_id: input.request_id.as_str(),
                    idempotency_key: input.idempotency_key.as_str(),
                    turn_state_version: input.turn_state_version,
                    decision,
                    binding,
                })),
            )
            .await?;
        if result.approval_id != input.approval_id.as_str() {
            return Err(ClientError::Protocol(
                "approval receipt belongs to another request",
            ));
        }
        Ok(result)
    }

    pub async fn get_snapshot(&self, session: &SessionId) -> Result<SessionSnapshot, ClientError> {
        let path = session_path(session, "/snapshot")?;
        let snapshot: SessionSnapshot = self.transport.json(Method::GET, &path, None).await?;
        crate::wire::validate_snapshot(snapshot, session)
    }

    /// 读取当前会话中完成事件引用的助手消息。
    pub async fn get_message(
        &self,
        session: &SessionId,
        message_id: &str,
    ) -> Result<MessageOutput, ClientError> {
        if message_id.trim().is_empty()
            || matches!(message_id, "." | "..")
            || matches!(session.as_str(), "." | "..")
            || message_id.chars().any(char::is_control)
        {
            return Err(ClientError::Protocol("invalid message ID"));
        }
        let path = session_path(session, &format!("/messages/{}", encode(message_id)))?;
        let message: MessageOutput = self.transport.json(Method::GET, &path, None).await?;
        if message.session_id != session.as_str()
            || message.message_id != message_id
            || message.turn_id.trim().is_empty()
        {
            return Err(ClientError::Protocol(
                "message does not match the requested Session or ID",
            ));
        }
        Ok(message)
    }

    pub async fn read_events(
        &self,
        session: &SessionId,
        cursor: Option<&EventCursor>,
        limit: usize,
    ) -> Result<EventPage, ClientError> {
        let after = page_cursor(session, cursor, limit)?;
        let path = event_path(session, "", &after, limit)?;
        let page: WirePage = self.transport.json(Method::GET, &path, None).await?;
        page.validate(&after, limit)
    }

    /// 返回快照、投影重置标记与后续订阅；调用方先按标记重建投影再消费事件。
    pub async fn subscribe_events(
        &self,
        session: &SessionId,
        mode: SubscriptionTransport,
        cursor: Option<&EventCursor>,
    ) -> Result<ResumedSubscription, ClientError> {
        self.resume_events(session, mode, cursor).await
    }

    async fn subscribe_websocket(
        &self,
        session: &SessionId,
        cursor: &EventCursor,
    ) -> Result<EventSubscription, ClientError> {
        let after = page_cursor(session, Some(cursor), DEFAULT_EVENT_PAGE_SIZE)?;
        let path = event_path(session, "/ws", &after, DEFAULT_EVENT_PAGE_SIZE)?;
        let connection =
            SubscriptionConnection::websocket(self.transport.open_websocket(&path).await?);
        Ok(EventSubscription::new(connection, after))
    }

    /// 恢复订阅；SSE 先连流再取屏障快照。传入游标必须对应调用方保留的投影。
    pub async fn resume_events(
        &self,
        session: &SessionId,
        mode: SubscriptionTransport,
        cursor: Option<&EventCursor>,
    ) -> Result<ResumedSubscription, ClientError> {
        page_cursor(session, cursor, DEFAULT_EVENT_PAGE_SIZE)?;
        if mode == SubscriptionTransport::Sse {
            let (stream, snapshot) =
                crate::subscription::BusSubscription::open(&self.transport, session).await?;
            let cursor = EventCursor::new(session.clone(), snapshot.last_sequence)
                .map_err(|_| ClientError::Protocol("invalid snapshot cursor"))?;
            return Ok(ResumedSubscription {
                snapshot,
                reset_projection: true,
                subscription: EventSubscription::new(SubscriptionConnection::Sse(stream), cursor),
            });
        }
        let snapshot = self.get_snapshot(session).await?;
        let base = EventCursor::new(session.clone(), snapshot.last_sequence)
            .map_err(|_| ClientError::Protocol("invalid snapshot cursor"))?;
        let known = cursor.filter(|known| known.session_id() == session);
        let error = match self
            .subscribe_websocket(session, known.unwrap_or(&base))
            .await
        {
            Ok(subscription) => {
                return Ok(ResumedSubscription {
                    snapshot,
                    reset_projection: known.is_none(),
                    subscription,
                });
            }
            Err(error) if invalid_resume_cursor(&error) => error,
            Err(error) => return Err(error),
        };
        // 游标错误内的合法快照可能比重连前读取的版本更新。旧服务仍用已读取的快照。
        let (snapshot, base) = match error.event_cursor_reset(session) {
            Some(reset) => reset,
            None if known.is_some() => (snapshot, base),
            None => return Err(error),
        };
        let subscription = self.subscribe_websocket(session, &base).await?;
        Ok(ResumedSubscription {
            snapshot,
            reset_projection: true,
            subscription,
        })
    }

    /// List the slash commands currently contributed by mounted plugins.
    pub async fn list_slash_commands(
        &self,
    ) -> Result<skill_command_contracts::wire::SlashCommandListResponse, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/slash-commands", None)
            .await
    }

    /// Execute a raw `/name args` line through the server-side registry.
    /// The result is shown to the user and is never sent to the model.
    pub async fn execute_slash_command(
        &self,
        line: &str,
        session_id: Option<&str>,
    ) -> Result<skill_command_contracts::wire::SlashCommandExecuteResponse, ClientError> {
        let body = skill_command_contracts::wire::SlashCommandExecuteRequest {
            line: line.to_owned(),
            session_id: session_id.map(str::to_owned),
        };
        self.transport
            .json(
                Method::POST,
                "/api/v1/slash-commands/execute",
                Some(json!(body)),
            )
            .await
    }
    // ----- Skills (Agent-extension design; install is out of scope) -----

    pub async fn list_skills(
        &self,
    ) -> Result<skill_command_contracts::wire::SkillListResponse, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/skills", None)
            .await
    }

    pub async fn skill_exists(
        &self,
        name: &str,
    ) -> Result<skill_command_contracts::wire::SkillExistsResponse, ClientError> {
        let path = format!("/api/v1/skills/{}/exists", encode(name));
        self.transport.json(Method::GET, &path, None).await
    }

    pub async fn skill_detail(
        &self,
        name: &str,
    ) -> Result<skill_command_contracts::wire::SkillDetailResponse, ClientError> {
        let path = format!("/api/v1/skills/{}/detail", encode(name));
        self.transport.json(Method::GET, &path, None).await
    }

    pub async fn enable_skill(
        &self,
        name: &str,
        state: Option<&str>,
    ) -> Result<skill_command_contracts::wire::SkillStateResponse, ClientError> {
        let path = format!("/api/v1/skills/{}/enable", encode(name));
        let body = skill_command_contracts::wire::SkillEnableRequest {
            state: state.map(str::to_owned),
        };
        self.transport
            .json(Method::POST, &path, Some(json!(body)))
            .await
    }

    pub async fn disable_skill(
        &self,
        name: &str,
    ) -> Result<skill_command_contracts::wire::SkillStateResponse, ClientError> {
        let path = format!("/api/v1/skills/{}/disable", encode(name));
        self.transport.json(Method::POST, &path, None).await
    }

    pub async fn delete_skill(
        &self,
        name: &str,
    ) -> Result<skill_command_contracts::wire::DeleteReceipt, ClientError> {
        let path = format!("/api/v1/skills/{}", encode(name));
        self.transport.json(Method::DELETE, &path, None).await
    }

    pub async fn validate_skill(
        &self,
        path: &str,
    ) -> Result<skill_command_contracts::wire::SkillValidateResponse, ClientError> {
        let body = skill_command_contracts::wire::SkillValidateRequest {
            path: path.to_owned(),
        };
        self.transport
            .json(Method::POST, "/api/v1/skills/validate", Some(json!(body)))
            .await
    }

    // ----- Prompt-command assets (install is out of scope) -----

    pub async fn list_commands(
        &self,
    ) -> Result<skill_command_contracts::wire::CommandListResponse, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/commands", None)
            .await
    }

    pub async fn list_all_commands(
        &self,
    ) -> Result<skill_command_contracts::wire::CommandAllResponse, ClientError> {
        self.transport
            .json(Method::GET, "/api/v1/commands/all", None)
            .await
    }

    pub async fn command_detail(
        &self,
        name: &str,
    ) -> Result<skill_command_contracts::wire::CommandView, ClientError> {
        let path = format!("/api/v1/commands/{}", encode(name));
        self.transport.json(Method::GET, &path, None).await
    }

    pub async fn delete_command(
        &self,
        name: &str,
    ) -> Result<skill_command_contracts::wire::DeleteReceipt, ClientError> {
        let path = format!("/api/v1/commands/{}", encode(name));
        self.transport.json(Method::DELETE, &path, None).await
    }

    /// 释放 SDK 的控制连接；独立订阅由其持有者关闭。
    pub fn close(self) {}
}

fn invalid_resume_cursor(error: &ClientError) -> bool {
    match error {
        ClientError::Api(problem) => matches!(
            (problem.status, problem.code.as_str()),
            (400, "validation") | (409, "conflict")
        ),
        ClientError::HttpStatus(status) => matches!(status, 400 | 409),
        _ => false,
    }
}

fn page_cursor(
    session: &SessionId,
    cursor: Option<&EventCursor>,
    limit: usize,
) -> Result<EventCursor, ClientError> {
    EventPageRequest::new(session.clone(), cursor.map(EventCursor::to_cursor), limit)
        .map_err(|_| ClientError::Protocol("invalid event page limit or Session cursor"))?;
    cursor.cloned().map_or_else(
        || {
            EventCursor::new(session.clone(), 0)
                .map_err(|_| ClientError::Protocol("empty Session ID"))
        },
        Ok,
    )
}

fn event_path(
    session: &SessionId,
    suffix: &str,
    cursor: &EventCursor,
    limit: usize,
) -> Result<String, ClientError> {
    let path = session_path(session, "/events")?;
    Ok(format!(
        "{path}{suffix}?cursor={}&limit={limit}",
        encode(&cursor.to_string())
    ))
}

fn session_path(session: &SessionId, suffix: &str) -> Result<String, ClientError> {
    let id = session.as_str();
    if id.trim().is_empty() || id.contains(':') || id.chars().any(char::is_control) {
        return Err(ClientError::Protocol("invalid Session ID"));
    }
    Ok(format!("/api/v1/sessions/{}{suffix}", encode(id)))
}

pub(crate) fn encode(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'~' | b'.') {
            result.push(char::from(byte));
        } else {
            write!(result, "%{byte:02X}").expect("writing to String does not fail");
        }
    }
    result
}
