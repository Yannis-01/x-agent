use crate::{FileTools, Message, Model, SkillCatalog, ToolCall, model::Action};
use cordis_kernel::{GenerationCancellation, Service};
use std::{io, sync::Arc};

pub struct Agent {
    pub(crate) generation: GenerationCancellation,
    pub(crate) tools: Arc<FileTools>,
    pub(crate) skills: Arc<SkillCatalog>,
    pub(crate) model: Arc<Model>,
}

impl Service for Agent {
    const NAME: &'static str = "tutorial.agent.loop";
}

#[derive(Debug)]
pub struct TurnResult {
    pub messages: Vec<Message>,
    pub answer: String,
}

impl Agent {
    pub async fn run(&self, task: &str, max_steps: usize) -> io::Result<TurnResult> {
        self.run_with_history(task, max_steps, &[]).await
    }

    pub(crate) async fn run_with_history(
        &self,
        task: &str,
        max_steps: usize,
        history: &[Message],
    ) -> io::Result<TurnResult> {
        if task.len() > 4096 {
            return Err(io::Error::other("task exceeds 4096 bytes"));
        }
        let mut messages = self.skills.assemble(self.tools.workspace(), task);
        let current_user = messages.len() - 1;
        messages.splice(current_user..current_user, history.iter().cloned());
        let current_user = current_user + history.len();
        for id in 1..=max_steps.min(8) {
            if self.generation.is_cancelled() {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "agent generation is closed",
                ));
            }
            let action = tokio::select! {
                biased;
                _ = self.generation.cancelled() => return Err(io::Error::new(io::ErrorKind::Interrupted, "agent generation is closed")),
                action = self.model.next(&messages, self.tools.workspace().can_edit(), self.tools.workspace().host_bash()) => action.map_err(|error| io::Error::new(error.kind(), format!("model step {id}: {error}")))?,
            };
            match action {
                Action::Final(answer) => {
                    messages.push(Message::Assistant(answer.clone()));
                    messages.drain(current_user - history.len()..current_user);
                    return Ok(TurnResult { messages, answer });
                }
                Action::Tool {
                    id: remote_id,
                    tool,
                } => {
                    let start = if remote_id.is_none() { current_user } else { 0 };
                    let id = remote_id.unwrap_or_else(|| format!("call-{id}"));
                    if messages[start..]
                        .iter()
                        .any(|msg| matches!(msg, Message::Call { id: seen, .. } if seen == &id))
                    {
                        return Err(io::Error::other("model repeated a tool call ID"));
                    }
                    let outcome = if matches!(&tool, ToolCall::BashExec { .. }) {
                        let service = Arc::clone(&self.tools);
                        let call = tool.clone();
                        tokio::task::spawn_blocking(move || service.invoke(&call))
                            .await
                            .map_err(io::Error::other)?
                    } else {
                        self.tools.invoke(&tool)
                    }
                    .map_err(|error| error.to_string());
                    messages.push(Message::Call {
                        id: id.clone(),
                        tool,
                    });
                    messages.push(Message::Result { id, outcome });
                }
            }
        }
        Err(io::Error::other("step budget exceeded"))
    }
}
