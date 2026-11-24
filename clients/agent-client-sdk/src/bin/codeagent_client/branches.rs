//! 会话分支的命令行参数。

use super::CliResult;
use agent_client_sdk::{CreateBranch, SessionBranch};

pub(super) fn create_branch(branch: &str, options: &[&str]) -> CliResult<CreateBranch> {
    let mut input = CreateBranch {
        branch_id: branch.into(),
        parent_branch_id: None,
        fork_event_id: None,
    };
    let (pairs, remainder) = options.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err("Expected a value after each branch option.".into());
    }
    for pair in pairs {
        match pair {
            ["--parent", parent] if input.parent_branch_id.is_none() => {
                input.parent_branch_id = Some((*parent).into());
            }
            ["--fork", event] if input.fork_event_id.is_none() => {
                input.fork_event_id = Some((*event).into());
            }
            _ => return Err("Unknown or repeated branch option.".into()),
        }
    }
    Ok(input)
}

pub(super) fn select_branch(session: &str, options: &[&str]) -> CliResult<Option<SessionBranch>> {
    match options {
        [] => Ok(None),
        ["--branch", branch] => Ok(Some(SessionBranch {
            session_id: session.into(),
            branch_id: (*branch).into(),
        })),
        _ => Err("Expected --branch followed by a branch ID.".into()),
    }
}
