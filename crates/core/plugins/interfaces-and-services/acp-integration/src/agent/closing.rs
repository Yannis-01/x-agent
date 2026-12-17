//! Detach the IDE session immediately, but keep its lease until Core confirms shutdown.
use super::{Agent, PromptState, missing};
use core_runtime_services::acp::AcpOperation;
use serde_json::{Value, json};
use std::{io, sync::Arc, time::Duration};
use tokio::sync::watch;

pub(super) struct PendingClose {
    _lease: Option<Box<dyn Send + Sync>>,
    turn: PromptState,
    generation: Arc<()>,
    state: watch::Sender<CloseState>,
}

#[derive(Clone)]
enum CloseState {
    Ready,
    Waiting,
    Finished,
    Failed(String),
}

impl PendingClose {
    fn finish(self) {
        drop(self._lease);
        self.state.send_replace(CloseState::Finished);
    }
}

impl Agent {
    pub(super) async fn close_session(&self, id: &str) -> io::Result<Value> {
        let gate = self
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .map(|s| s.abort_gate.clone());
        let _guard = match &gate {
            Some(gate) => Some(gate.lock().await),
            None => None,
        };
        let mut status = {
            let mut sessions = self.sessions.lock().unwrap();
            let mut closing = self.closing.lock().unwrap();
            if let Some(session) = sessions.get(id) {
                if !gate
                    .as_ref()
                    .is_some_and(|gate| Arc::ptr_eq(gate, &session.abort_gate))
                {
                    return Err(missing());
                }
                let session = sessions.remove(id).unwrap();
                session.cancellation.send_modify(|rev| *rev += 1);
                self.permissions
                    .lock()
                    .unwrap()
                    .retain(|_, pending| pending.session_id != id);
                let Some(turn) = session.turn else {
                    return Ok(json!({}));
                };
                closing.insert(
                    id.to_owned(),
                    PendingClose {
                        _lease: session._lease,
                        turn,
                        generation: Arc::new(()),
                        state: watch::channel(CloseState::Ready).0,
                    },
                );
            } else if !closing.contains_key(id) {
                return Err(missing());
            }
            let pending = closing.get_mut(id).unwrap();
            let status = pending.state.subscribe();
            if !matches!(*pending.state.borrow(), CloseState::Waiting) {
                pending.state.send_replace(CloseState::Waiting);
                self.send_close_abort(id, pending, status.clone());
            }
            status
        };
        if let Ok(Ok(state)) = tokio::time::timeout(
            Duration::from_secs(3),
            status.wait_for(|s| !matches!(s, CloseState::Waiting)),
        )
        .await
            && let CloseState::Failed(message) = &*state
        {
            return Err(io::Error::other(message.clone()));
        }
        Ok(json!({}))
    }

    fn send_close_abort(
        &self,
        id: &str,
        pending: &PendingClose,
        mut done: watch::Receiver<CloseState>,
    ) {
        let generation = pending.generation.clone();

        let closing = Arc::downgrade(&self.closing);
        let kernel = self.kernel.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = done.wait_for(|s| matches!(s, CloseState::Finished)) => return,
                result = kernel.call(AcpOperation::SessionAbort, json!({"sessionID":id})) => result,
            };
            if let Some(closing) = closing.upgrade() {
                let mut closing = closing.lock().unwrap();
                if let Some(pending) = closing.get(&id)
                    && Arc::ptr_eq(&pending.generation, &generation)
                {
                    match result {
                        Ok(_) => {
                            closing.remove(&id).unwrap().finish();
                        }
                        Err(e) => {
                            pending
                                .state
                                .send_replace(CloseState::Failed(e.to_string()));
                        }
                    }
                }
            }
        });
    }

    pub(super) fn confirm_closed_turn(&self, id: &str, ty: &str, p: &Value) {
        let mut closing = self.closing.lock().unwrap();
        if let Some(pending) = closing.get(id) {
            let confirmed = match &pending.turn {
                PromptState::Started(Some(run)) => {
                    ty == "session.completed" && p["promptID"].as_str() == Some(run)
                }
                PromptState::Started(None) => ty == "session.idle",
                PromptState::Submitting => false,
            };
            if confirmed {
                closing.remove(id).unwrap().finish();
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/agent/closing.rs"]
mod tests;
