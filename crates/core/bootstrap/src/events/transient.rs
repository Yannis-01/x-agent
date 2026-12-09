//! 实时信号共享有界环形缓冲区。发布只复制有限数据，持久事件始终独立读取。

use core_contracts::{CallContext, TransientUpdate};
use serde::Serialize;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::broadcast::{self, error::RecvError};

pub(super) const CAPACITY: usize = 128;
const MAX_TOKEN_BYTES: usize = 4 * 1024;
const MAX_UPDATE_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub(crate) struct TransientHub(broadcast::Sender<Arc<Signal>>);

impl Default for TransientHub {
    fn default() -> Self {
        let (channel, _) = broadcast::channel(CAPACITY);
        Self(channel)
    }
}

#[derive(PartialEq, Eq)]
struct Scope {
    owner: String,
    session: String,
}

struct Signal {
    scope: Arc<Scope>,
    turn: Arc<str>,
    turn_version: i64,
    attempt_open: Arc<AtomicBool>,
    id: String,
    at: OffsetDateTime,
    payload: Payload,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Payload {
    Token {
        text: String,
        token_index: u64,
        turn_state_version: i64,
    },
    Tool {
        operation: &'static str,
        phase: &'static str,
    },
}

impl TransientHub {
    pub(crate) async fn bind_routed(
        &self,
        call: &mut CallContext,
        turn_version: i64,
        scopes: Option<Arc<core_runtime_services::event_scopes::EventScopesService>>,
    ) -> Option<TurnSignals> {
        // 复用执行所属会话的既有绑定，SSE 的安装与订阅都不负责创建业务关系。
        let route = scopes.and_then(|scopes| scopes.0.session(call.session_id.as_ref()?.as_str()));
        self.bind_inner(call, turn_version, route)
    }

    /// 调用方必须先取得匹配的持久执行租约，随后才能绑定固定的主体、会话与 Turn。
    #[cfg(test)]
    pub(crate) fn bind(&self, call: &mut CallContext, turn_version: i64) -> Option<TurnSignals> {
        self.bind_inner(call, turn_version, None)
    }

    fn bind_inner(
        &self,
        call: &mut CallContext,
        turn_version: i64,
        route: Option<core_runtime_services::event_scopes::EventScopeBinding>,
    ) -> Option<TurnSignals> {
        let turn: Arc<str> = call.turn_id.as_ref()?.as_str().into();
        let scope = Arc::new(Scope {
            owner: call.subject_id.as_str().to_owned(),
            session: call.session_id.as_ref()?.as_str().to_owned(),
        });
        let channel = self.0.clone();
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).ok()?;
        let attempt_id = hex::encode(nonce);
        let route = route.map(|session| {
            session
                .turn(turn.to_string(), attempt_id.clone())
                .agent(format!("main:{attempt_id}"))
        });
        let cancellation = call.cancellation_token.clone();
        let live = Arc::new(AtomicBool::new(true));
        let observing = live.clone();
        let tokens = AtomicU64::new(0);
        let events = AtomicU64::new(0);
        call.set_transient_sink(move |update| {
            if !observing.load(Ordering::Acquire) {
                return;
            }
            let send = |payload| {
                let Ok(id) =
                    events.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                else {
                    return;
                };
                // 标识仅依赖本次尝试，不能通过跨会话的全局计数推断其他活动。
                if let Some(binding) = &route {
                    let mut properties = serde_json::to_value(&payload).unwrap_or_default();
                    properties["turnID"] = serde_json::json!(&*turn);
                    properties["turnStateVersion"] = serde_json::json!(turn_version);
                    properties["attemptID"] = serde_json::json!(attempt_id);
                    properties["streamSequence"] = serde_json::json!(id + 1);
                    properties["occurredAt"] = serde_json::json!(
                        OffsetDateTime::now_utc()
                            .format(&Rfc3339)
                            .unwrap_or_default()
                    );
                    let event_type = match payload {
                        Payload::Token { .. } => "message.part.delta",
                        Payload::Tool { .. } => "message.part.updated",
                    };
                    let publish = || {
                        binding.publish_sync(
                            format!("{attempt_id}:{id}"),
                            OffsetDateTime::now_utc().unix_timestamp_nanos() as i64,
                            event_type.into(),
                            properties,
                        )
                    };
                    let receipt = if tokio::runtime::Handle::try_current().is_ok_and(|handle| {
                        handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread
                    }) {
                        tokio::task::block_in_place(publish)
                    } else {
                        publish()
                    };
                    if receipt.is_err() {
                        cancellation.cancel();
                        observing.store(false, Ordering::Release);
                        tracing::warn!("public_event_publication_failed");
                        return;
                    }
                }
                let _ = channel.send(Arc::new(Signal {
                    scope: scope.clone(),
                    turn: turn.clone(),
                    turn_version,
                    attempt_open: observing.clone(),
                    id: format!("live-{attempt_id}-{id}"),
                    at: OffsetDateTime::now_utc(),
                    payload,
                }));
            };
            // 只按此 Turn 尝试的文本计数。其他会话流量和工具进度不会造成假缺口。
            let next_token = || {
                tokens
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                    .ok()
                    .map(|n| n + 1)
            };
            match update {
                TransientUpdate::Token(mut text) if text.len() <= MAX_UPDATE_BYTES => {
                    while !text.is_empty() {
                        let end = text.floor_char_boundary(text.len().min(MAX_TOKEN_BYTES));
                        let (chunk, rest) = text.split_at(end);
                        let Some(token_index) = next_token() else {
                            return;
                        };
                        // 没有接收者也要计数，接入本次执行中段的连接可识别缺失首段。
                        if channel.receiver_count() != 0 || route.is_some() {
                            send(Payload::Token {
                                text: chunk.to_owned(),
                                token_index,
                                turn_state_version: turn_version,
                            });
                        }
                        text = rest;
                    }
                }
                TransientUpdate::ToolProgress { operation, phase } => {
                    if channel.receiver_count() != 0 || route.is_some() {
                        send(Payload::Tool {
                            operation,
                            phase: phase.as_str(),
                        });
                    }
                }
                TransientUpdate::Token(_) => {
                    let _ = next_token();
                }
            }
        });
        Some(TurnSignals(live))
    }

    pub(super) fn subscribe(&self, owner: String, session: String) -> Receiver {
        Receiver {
            scope: Scope { owner, session },
            channel: self.0.subscribe(),
            #[cfg(test)]
            stream_sequence: 0,
        }
    }
}

pub(crate) struct TurnSignals(Arc<AtomicBool>);

impl Drop for TurnSignals {
    fn drop(&mut self) {
        // Provider 或阻塞调用保存的上下文副本也不能延长 Turn 的观察期。
        self.0.store(false, Ordering::Release);
    }
}

pub(super) struct Receiver {
    scope: Scope,
    channel: broadcast::Receiver<Arc<Signal>>,
    #[cfg(test)]
    stream_sequence: i64,
}

impl Receiver {
    pub(super) async fn recv(&mut self) -> Option<Frame> {
        loop {
            let signal = match self.channel.recv().await {
                Ok(signal) if *signal.scope == self.scope => signal,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return None,
            };
            #[cfg(test)]
            let sequence = {
                self.stream_sequence = self.stream_sequence.checked_add(1)?;
                self.stream_sequence
            };
            return Some(Frame {
                signal,
                #[cfg(test)]
                sequence,
            });
        }
    }
}

pub(super) struct Frame {
    signal: Arc<Signal>,
    #[cfg(test)]
    sequence: i64,
}

impl Frame {
    pub(super) fn event_type(&self) -> &'static str {
        match self.signal.payload {
            Payload::Token { .. } => "Token",
            Payload::Tool { .. } => "ToolProgress",
        }
    }

    pub(super) fn turn_id(&self) -> &str {
        &self.signal.turn
    }

    pub(super) fn turn_version(&self) -> i64 {
        self.signal.turn_version
    }

    pub(super) fn attempt_open(&self) -> bool {
        self.signal.attempt_open.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn wire(&self) -> impl Serialize + '_ {
        self.wire_at(self.sequence)
    }

    pub(super) fn wire_at(&self, sequence: i64) -> impl Serialize + '_ {
        #[derive(Serialize)]
        struct View<'a> {
            event_id: &'a str,
            event_type: &'static str,
            event_version: u32,
            durability: &'static str,
            session_id: &'a str,
            turn_id: &'a str,
            stream_sequence: i64,
            occurred_at: String,
            payload: &'a Payload,
        }
        View {
            event_id: &self.signal.id,
            event_type: self.event_type(),
            event_version: 1,
            durability: "transient",
            session_id: &self.signal.scope.session,
            turn_id: self.turn_id(),
            stream_sequence: sequence,
            occurred_at: self
                .signal
                .at
                .format(&Rfc3339)
                .unwrap_or_else(|_| "1970-01-01T00:00:00Z".into()),
            payload: &self.signal.payload,
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/events/transient/tests.rs"]
mod tests;
