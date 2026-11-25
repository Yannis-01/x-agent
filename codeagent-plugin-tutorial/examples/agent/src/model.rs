use crate::{Message, ToolCall};
use cordis_kernel::Service;
use std::io;

pub struct MockModel;

pub struct Model {
    backend: Backend,
}

enum Backend {
    Mock(MockModel),
    Remote(Box<crate::RemoteModel>),
}

impl Service for Model {
    const NAME: &'static str = "tutorial.agent.model";
}

impl Model {
    pub fn mock() -> Self {
        Self {
            backend: Backend::Mock(MockModel),
        }
    }
    pub fn remote(remote: crate::RemoteModel) -> Self {
        Self {
            backend: Backend::Remote(Box::new(remote)),
        }
    }

    pub(crate) async fn next(
        &self,
        messages: &[Message],
        can_edit: bool,
        host_bash: bool,
    ) -> io::Result<Action> {
        match &self.backend {
            Backend::Mock(model) => Ok(model.next(messages, can_edit)),
            Backend::Remote(model) => model.next(messages, can_edit, host_bash).await,
        }
    }
}

pub(crate) enum Action {
    Tool { id: Option<String>, tool: ToolCall },
    Final(String),
}

impl MockModel {
    pub(crate) fn next(&self, messages: &[Message], can_edit: bool) -> Action {
        let call = |tool| Action::Tool { id: None, tool };
        let user = messages
            .iter()
            .rposition(|message| matches!(message, Message::User(_)));
        let results = messages[user.map_or(0, |index| index + 1)..]
            .iter()
            .filter_map(|message| match message {
                Message::Result { outcome, .. } => Some(outcome),
                _ => None,
            })
            .collect::<Vec<_>>();
        if let Some(Err(error)) = results.last() {
            return Action::Final(format!("Stopped: {error}"));
        }
        let found = |text: &str| text.lines().any(|line| line == "notes.txt");
        match results.as_slice() {
            [] => call(ToolCall::Search {
                query: "TODO".into(),
            }),
            [Ok(paths)] if found(paths) => call(ToolCall::Read {
                path: "notes.txt".into(),
            }),
            [Ok(_), Ok(text)]
                if can_edit
                    && text.matches("TODO").count() == 1
                    && messages.iter().any(|m| {
                        matches!(
                            m,
                            Message::Skill {
                                name: "safe-edit",
                                ..
                            }
                        )
                    }) =>
            {
                call(ToolCall::Edit {
                    path: "notes.txt".into(),
                    old: "TODO".into(),
                    new: "DONE".into(),
                })
            }
            [_, _, Ok(_)] => call(ToolCall::Read {
                path: "notes.txt".into(),
            }),
            [_, _, _, Ok(text)] if text.contains("DONE") && !text.contains("TODO") => {
                Action::Final("Updated notes.txt and verified the result.".into())
            }
            _ => Action::Final("No matching edit to perform or verify.".into()),
        }
    }
}
