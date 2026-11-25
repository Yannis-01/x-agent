use crate::{ToolCall, Workspace};
use cordis_kernel::Service;

#[derive(Clone, Debug)]
pub enum Message {
    System(&'static str),
    Skill {
        name: &'static str,
        instructions: &'static str,
    },
    User(String),
    Call {
        id: String,
        tool: ToolCall,
    },
    Result {
        id: String,
        outcome: Result<String, String>,
    },
    Assistant(String),
}

pub struct Skill {
    pub name: &'static str,
    pub keyword: &'static str,
    pub instructions: &'static str,
}

pub struct SkillCatalog(pub Vec<Skill>);
impl Service for SkillCatalog {
    const NAME: &'static str = "tutorial.agent.skills";
}

impl SkillCatalog {
    pub fn demo() -> Self {
        Self(vec![Skill {
            name: "safe-edit",
            keyword: "edit",
            instructions: include_str!("../skills/safe-edit/SKILL.md"),
        }])
    }

    pub(crate) fn assemble(&self, workspace: &Workspace, task: &str) -> Vec<Message> {
        let mut messages = vec![Message::System(if workspace.host_bash() {
            "Use workspace tools for files. Host bash is enabled; use a command name and separate arguments, only as needed for the user task."
        } else if workspace.can_edit() {
            "Use list_tree, search, read and exact-match edit inside the demo workspace. The bash tool supports only pwd and ls. Use system_time for the current UTC time."
        } else {
            "Use list_tree, search and read inside the workspace. Editing is disabled. Use system_time for the current UTC time."
        })];
        let task_lower = task.to_ascii_lowercase();
        for skill in &self.0 {
            if task_lower.contains(skill.keyword) {
                messages.push(Message::Skill {
                    name: skill.name,
                    instructions: skill.instructions,
                });
            }
        }
        messages.push(Message::User(task.to_owned()));
        messages
    }
}
