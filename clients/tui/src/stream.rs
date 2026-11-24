//! 从认证的公开事件流读取并续订会话事件。

use agent_client_sdk::{
    Client, ClientError, Event, EventSubscription, ResumedSubscription, SessionRecoveryState,
    SessionSnapshot, SubscriptionTransport,
};
use agent_contracts::{EventCursor, SessionId};
use std::{future::Future, net::SocketAddr, time::Duration};
use tokio::{sync::mpsc, time::sleep};

pub enum Update {
    Event(Event),
    Retry,
    RecoveryRequired,
    Reconnected {
        client: Box<Client>,
        snapshot: Box<SessionSnapshot>,
        reset_projection: bool,
    },
    Failed(ClientError),
}

pub struct Follower {
    client: Client,
    transport: SubscriptionTransport,
}

impl Follower {
    pub fn new(client: Client) -> crate::Result<Self> {
        let transport = transport(&client)?;
        Ok(Self { client, transport })
    }

    pub async fn open(
        &self,
        session: &SessionId,
    ) -> Result<Option<ResumedSubscription>, ClientError> {
        let snapshot = self.client.get_snapshot(session).await?;
        // 隔离快照只提供诊断，不能作为事件订阅或命令投影的基线。
        if requires_recovery(&snapshot) {
            return Ok(None);
        }
        let base = snapshot_cursor(&snapshot, session)?;
        let (snapshot, subscription) = match self
            .client
            .subscribe_events(session, self.transport, Some(&base))
            .await
        {
            Ok(subscription) => (snapshot, subscription),
            Err(error) => {
                let Some((snapshot, base)) = cursor_reset(&error, session) else {
                    return Err(error);
                };
                let subscription = self
                    .client
                    .subscribe_events(session, self.transport, Some(&base))
                    .await?;
                (snapshot, subscription)
            }
        };
        Ok(Some(ResumedSubscription {
            snapshot,
            reset_projection: true,
            subscription,
        }))
    }

    pub async fn follow<F: Future<Output = Result<Client, ClientError>>>(
        self,
        session: SessionId,
        mut stream: EventSubscription,
        updates: mpsc::Sender<Update>,
        connect: impl Fn() -> F,
    ) {
        drop(self);
        let initial_backoff = Duration::from_millis(500);
        let mut backoff = initial_backoff;
        loop {
            match stream.next_event().await {
                Ok(Some(event)) => {
                    if updates.send(Update::Event(event)).await.is_err() {
                        return;
                    }
                    backoff = initial_backoff;
                    continue;
                }
                Ok(None) => {}
                Err(error) if is_session_recovery_required(&error) => {
                    let _ = updates.send(Update::RecoveryRequired).await;
                    return;
                }
                Err(error) if permanent(&error) && status(&error) != Some(401) => {
                    let _ = updates.send(Update::Failed(error)).await;
                    return;
                }
                Err(_) => {}
            }

            if updates.send(Update::Retry).await.is_err() {
                return;
            }
            let cursor = stream.cursor().clone();
            drop(stream);
            loop {
                sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(8));
                let resumed = async {
                    // 先用当前凭据和服务能力重新认证，再读取快照与恢复事件。
                    let client = connect().await?;
                    let transport = transport(&client)?;
                    // 即使快照已推进，当前终端仍保有投影。先从原游标补齐断线期间的事实。
                    let snapshot = client.get_snapshot(&session).await?;
                    if requires_recovery(&snapshot) {
                        return Ok(None);
                    }
                    match client
                        .subscribe_events(&session, transport, Some(&cursor))
                        .await
                    {
                        Ok(next) => Ok(Some((client, next, snapshot, false))),
                        Err(error) if is_session_recovery_required(&error) => Ok(None),
                        Err(error) if matches!(status(&error), Some(400 | 409)) => {
                            // 先用游标拒绝附带的同会话快照。旧服务继续用已认证读取的快照。
                            let (snapshot, base) = match cursor_reset(&error, &session) {
                                Some(reset) => reset,
                                None => {
                                    let base = snapshot_cursor(&snapshot, &session)?;
                                    (snapshot, base)
                                }
                            };
                            let next = client
                                .subscribe_events(&session, transport, Some(&base))
                                .await?;
                            Ok(Some((client, next, snapshot, true)))
                        }
                        Err(error) => Err(error),
                    }
                }
                .await;
                match resumed {
                    Ok(Some((client, next, snapshot, reset_projection))) => {
                        if updates
                            .send(Update::Reconnected {
                                client: Box::new(client),
                                snapshot: Box::new(snapshot),
                                reset_projection,
                            })
                            .await
                            .is_err()
                        {
                            return;
                        }
                        stream = next;
                        break;
                    }
                    Ok(None) => {
                        let _ = updates.send(Update::RecoveryRequired).await;
                        return;
                    }
                    Err(error) if is_session_recovery_required(&error) => {
                        let _ = updates.send(Update::RecoveryRequired).await;
                        return;
                    }
                    Err(error)
                        if permanent(&error) || matches!(status(&error), Some(400 | 409)) =>
                    {
                        let _ = updates.send(Update::Failed(error)).await;
                        return;
                    }
                    Err(_) => {}
                }
            }
        }
    }
}

pub(crate) fn requires_recovery(snapshot: &SessionSnapshot) -> bool {
    matches!(snapshot.state.as_str(), "RecoveryError" | "Recovering")
        || snapshot.recovery.as_ref().is_some_and(|recovery| {
            matches!(
                recovery.state,
                SessionRecoveryState::RecoveryError | SessionRecoveryState::Recovering
            )
        })
}

fn cursor_reset(
    error: &ClientError,
    session: &SessionId,
) -> Option<(SessionSnapshot, EventCursor)> {
    // 事件位置正确也不代表快照正文能完整重建终端投影。
    error
        .event_cursor_reset(session)
        .filter(|(snapshot, _)| crate::screen::can_restore_snapshot(snapshot))
}

fn snapshot_cursor(
    snapshot: &SessionSnapshot,
    session: &SessionId,
) -> Result<EventCursor, ClientError> {
    EventCursor::new(session.clone(), snapshot.last_sequence)
        .map_err(|_| ClientError::Protocol("invalid snapshot cursor"))
}

pub(crate) fn is_session_recovery_required(error: &ClientError) -> bool {
    matches!(error, ClientError::Api(problem) if problem.status == 409 && problem.code == "session_recovery_required")
}

pub(crate) async fn connect_ordinary(address: SocketAddr) -> Result<Client, ClientError> {
    use agent_local_credentials::CredentialError;

    let token = tokio::task::spawn_blocking(move || agent_local_credentials::client_token(address))
        .await
        .map_err(|_| ClientError::Protocol("本机普通设备凭据读取中断。"))?
        .map_err(|error| match error {
            CredentialError::InvalidEndpoint => ClientError::NonLoopback,
            CredentialError::InvalidCredential => ClientError::InvalidToken,
            _ => ClientError::Protocol("本机普通设备凭据不可用。"),
        })?;
    Client::connect(address, token.as_ref().map(|token| token.as_str())).await
}

fn transport(client: &Client) -> Result<SubscriptionTransport, ClientError> {
    let supported = &client.capabilities().transports;
    if supported.iter().any(|transport| transport == "sse") {
        Ok(SubscriptionTransport::Sse)
    } else if supported.iter().any(|transport| transport == "websocket") {
        Ok(SubscriptionTransport::WebSocket)
    } else {
        Err(ClientError::Protocol(
            "事件订阅需要服务开启 SSE 或 WebSocket。",
        ))
    }
}

fn status(error: &ClientError) -> Option<u16> {
    match error {
        ClientError::Api(problem) => Some(problem.status),
        ClientError::HttpStatus(status) => Some(*status),
        _ => None,
    }
}

fn permanent(error: &ClientError) -> bool {
    // 完整性或协议错误会在相同游标重现，应显示错误并停止后台重连。
    matches!(
        error,
        ClientError::Decode(_)
            | ClientError::Protocol(_)
            | ClientError::ProtocolVersion(_)
            | ClientError::ResponseTooLarge
            | ClientError::InvalidToken
            | ClientError::NonLoopback
    ) || status(error)
        .is_some_and(|code| (400..500).contains(&code) && !matches!(code, 400 | 409 | 429))
}

#[cfg(test)]
#[path = "../tests/unit/stream/tests.rs"]
mod tests;
