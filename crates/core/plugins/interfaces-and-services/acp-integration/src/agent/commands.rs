use super::{Agent, Session, missing};
use core_runtime_services::acp::{AcpCommand, AcpCommandOutcome};
use serde_json::json;
use std::io;
use tokio::sync::{mpsc, watch};

impl Agent {
    pub(super) async fn text(&self, id: &str, text: &str) {
        self.update(
            id,
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}),
        )
        .await;
    }
    pub(super) async fn command(&self, id: &str, line: &str) -> io::Result<AcpCommandOutcome> {
        let (name, args) = line[1..].split_once(' ').unwrap_or((&line[1..], ""));
        let name = name.to_lowercase();
        let (directory, model, mode) = {
            let sessions = self.sessions.lock().unwrap();
            let s = sessions.get(id).ok_or_else(missing)?;
            (
                s.cwd.clone(),
                s.state["models"]["currentModelId"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned(),
                s.state["modes"]["currentModeId"].clone(),
            )
        };
        let (progress, mut messages) = mpsc::channel(16);
        let request = AcpCommand {
            session_id: id,
            directory: &directory,
            name: &name,
            arguments: args.trim(),
            model: &model,
            progress,
        };
        let operation = self.kernel.command(request);
        tokio::pin!(operation);
        let mut open = true;
        let outcome = loop {
            tokio::select! {
                biased;
                message=messages.recv(),if open=>match message{Some(text)=>self.text(id,&text).await,None=>open=false},
                r=&mut operation=>break r?,
            }
        };
        while let Ok(text) = messages.try_recv() {
            self.text(id, &text).await;
        }
        if matches!(outcome, AcpCommandOutcome::Unhandled) {
            let method = match name.as_str() {
                "clear" => "session/new",
                "fork" => "session/fork",
                _ => return Ok(outcome),
            };
            // The editor still owns the original session. Do not replay fork
            // history into a session it has not opened yet.
            let params = json!({"cwd":directory,"sessionId":id,"_meta":{"permissionMode":mode}});
            let (_, created) = self.open_session(method, &params, false).await?;
            return Ok(AcpCommandOutcome::NewSession {
                message: Some(format!("Created session {}", created.id)),
                id: created.id,
            });
        }
        Ok(outcome)
    }
    pub(super) fn copy_session(&self, id: &str, new_id: String) -> io::Result<()> {
        if new_id.is_empty() {
            return Err(io::Error::other("command returned empty session ID"));
        }
        let mut sessions = self.sessions.lock().unwrap();
        let s = sessions.get(id).ok_or_else(missing)?;
        if sessions.contains_key(&new_id) {
            return Ok(());
        }
        let new = Session {
            _lease: self.kernel.claim_session(&new_id)?,
            cwd: s.cwd.clone(),
            state: s.state.clone(),
            commands: Default::default(),
            gate: Default::default(),
            abort_gate: Default::default(),
            cancellation: watch::channel(0).0,
            turn: None,
            receipt: None,
            completion: None,
            decision_failure: None,
            reason: "end_turn",
            tools: Default::default(),
            children: Default::default(),
            subagent_tools: Default::default(),
            usage: [0; 4],
            usage_pushed: false,
            streamed_text: false,
            assistant_message: None,
            context_size: 200000,
            assistant_usage: None,
            assistant_model: None,
        };
        sessions.entry(new_id).or_insert(new);
        Ok(())
    }
}
