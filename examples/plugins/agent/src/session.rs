use crate::{Agent, Message, TurnResult};
use cordis_rs::{GenerationCancellation, Service};
use std::{collections::VecDeque, io, sync::Arc};

const HISTORY_TURNS: usize = 4;

/// Creates independent, in-memory conversations over the current Agent generation.
pub struct Interaction {
    pub(crate) agent: Arc<Agent>,
    pub(crate) generation: GenerationCancellation,
}

impl Service for Interaction {
    const NAME: &'static str = "tutorial.agent.interaction";
}

impl Interaction {
    pub fn session(&self) -> Session {
        Session {
            agent: Arc::clone(&self.agent),
            generation: self.generation.clone(),
            history: VecDeque::new(),
        }
    }
}

pub struct Session {
    agent: Arc<Agent>,
    generation: GenerationCancellation,
    history: VecDeque<Vec<Message>>,
}

impl Session {
    pub fn reset(&mut self) {
        self.history.clear();
    }

    pub async fn send(&mut self, task: &str) -> io::Result<TurnResult> {
        if self.generation.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "interaction generation is closed",
            ));
        }
        if task.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "message must not be empty",
            ));
        }
        let history: Vec<_> = self.history.iter().flatten().cloned().collect();
        let turn = tokio::select! {
            biased;
            _ = self.generation.cancelled() => return Err(io::Error::new(io::ErrorKind::Interrupted, "interaction generation is closed")),
            result = self.agent.run_with_history(task, 8, &history) => result?,
        };
        let messages = turn
            .messages
            .iter()
            .filter(|message| !matches!(message, Message::System(_) | Message::Skill { .. }))
            .cloned()
            .collect();
        if self.history.len() == HISTORY_TURNS {
            self.history.pop_front();
        }
        self.history.push_back(messages);
        Ok(turn)
    }
}
