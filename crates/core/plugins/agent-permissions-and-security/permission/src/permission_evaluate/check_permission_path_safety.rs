//! 路径安全检查：目录范围 → 点文件 → cd+git 组合；只做安全检查，不做模式决策。
use super::check_path_in_working_directory::WorkingDirectories;
use crate::contracts::permission::*;
use crate::permission_rules::parse_permission_rules::{
    DOTFILE, EXTERNAL_DIRECTORY_READ, EXTERNAL_DIRECTORY_WRITE,
};
use crate::permission_rules::preprocess_permission_command::split_permission_command;
use serde_json::json;
use std::{path::Path, sync::Arc};

/// 判断路径中是否有一段以 `.` 开头（点文件）。
pub fn is_dotfile(path: &Path) -> bool {
    path.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|segment| segment.starts_with('.') && segment != "." && segment != "..")
    })
}

/// 判断 Bash 命令是否先 cd 到允许目录之外、之后又执行 git。
pub fn is_cd_git_combination(command: &str, directories: &WorkingDirectories) -> bool {
    let mut outside = false;
    for sub in split_permission_command(
        command,
        crate::permission_rules::preprocess_permission_command::CommandShell::Bash,
    ) {
        let tokens: Vec<&str> = sub.split_whitespace().collect();
        match tokens.first().copied() {
            Some("cd") => {
                if let Some(target) = tokens.get(1) {
                    outside = !directories.is_path_in_working_directory(Path::new(target));
                }
            }
            Some("git") if outside => return true,
            _ => {}
        }
    }
    false
}

// 用虚拟工具名查询规则：交给本次判断使用的检查项完成。
// 返回 None 表示没有任何规则命中，调用方据此区分“未配置”和“显式配置为询问”。
async fn match_virtual_rule(
    name: &str,
    eval: &Evaluation,
    policies: &[Arc<dyn PermissionPolicy>],
) -> Result<Option<DecisionVote>, PermissionError> {
    let mut virtual_eval = eval.clone();
    virtual_eval.request.tool_name = name.to_owned();
    virtual_eval.request.input = json!({});
    let Some(policy) = policies.first() else {
        return Ok(None);
    };
    let result = policy.evaluate(&virtual_eval).await?;
    Ok(if result.reason == "no rule matched" {
        None
    } else {
        Some(result.vote)
    })
}

/// 按顺序执行路径安全检查并返回最终结果。
///
/// `confine` 为假表示当前模式不限定目录（bypassPermissions、auto）：路径在允许目录之外时只有显式配置的
/// 拒绝规则生效，未配置或配置为询问都不改写结果 B。
/// 点文件检查和 cd+git 组合检查不受 `confine` 影响：前者只在显式配置了 `Dotfile` 拒绝规则时拦截，
/// 后者是内置的拒绝类检查，在所有模式下生效。
pub async fn check_permission_path_safety(
    result_b: DecisionVote,
    eval: &Evaluation,
    policies: &[Arc<dyn PermissionPolicy>],
    directories: &WorkingDirectories,
    confine: bool,
) -> Result<VoteWithReason, PermissionError> {
    // 结果 B 已经是拒绝时直接返回，后续检查不会改写它。
    if result_b == DecisionVote::Deny {
        return Ok(VoteWithReason {
            vote: result_b,
            reason: "path safety: result is already denied".into(),
        });
    }
    let read_only = crate::permission_modes::is_read_only(eval);
    let path = crate::permission_modes::resolved_file_path(eval).map(Path::new);
    // 1. 工作目录范围检查。
    if let Some(path) = path
        && !directories.is_path_in_working_directory(path)
    {
        let name = if read_only {
            EXTERNAL_DIRECTORY_READ
        } else {
            EXTERNAL_DIRECTORY_WRITE
        };
        match match_virtual_rule(name, eval, policies).await? {
            // 配置为允许时继续后面的检查，结果 B 不变。
            Some(DecisionVote::Allow) => {}
            Some(DecisionVote::Deny) => {
                return Ok(VoteWithReason {
                    vote: DecisionVote::Deny,
                    reason: format!("{name} rule denied the operation"),
                });
            }
            // 未配置（没有意见）或配置为询问时，结果为询问；当前模式不限定目录时保持结果 B。
            _ if confine => {
                return Ok(VoteWithReason {
                    vote: DecisionVote::Ask,
                    reason: format!("{name}: path is outside the working directories"),
                });
            }
            _ => {}
        }
    }
    // 2. 点文件检查，只对写操作生效，只看工作目录以下的路径段。
    // 只有显式配置的拒绝规则在所有模式下拦截；询问规则与目录范围检查一样，在不限定目录的模式下跳过。
    if let Some(path) = path
        && !read_only
        && directories
            .relative_to_working_directory(path)
            .is_some_and(|relative| is_dotfile(&relative))
    {
        match match_virtual_rule(DOTFILE, eval, policies).await? {
            // 未配置或配置为允许时继续。
            None | Some(DecisionVote::Allow | DecisionVote::Abstain) => {}
            Some(DecisionVote::Deny) => {
                return Ok(VoteWithReason {
                    vote: DecisionVote::Deny,
                    reason: format!("{DOTFILE} rule denies the dotfile write"),
                });
            }
            // 询问规则只在限定目录的模式下生效；bypassPermissions 和 auto 保持模式结论。
            Some(DecisionVote::Ask) if confine => {
                return Ok(VoteWithReason {
                    vote: DecisionVote::Ask,
                    reason: format!("{DOTFILE} rule asks about the dotfile write"),
                });
            }
            Some(DecisionVote::Ask) => {}
        }
    }
    // 3. cd+git 组合安全否决检查，只对没有文件路径的 Bash 命令生效；属于内置拒绝，所有模式都执行。
    if path.is_none()
        && eval.request.tool_name == "Bash"
        && let Some(command) = eval
            .request
            .input
            .get("command")
            .and_then(serde_json::Value::as_str)
        && is_cd_git_combination(command, directories)
    {
        return Ok(VoteWithReason {
            vote: DecisionVote::Deny,
            reason: "cd outside the working directories followed by git is denied".into(),
        });
    }
    Ok(VoteWithReason {
        vote: result_b,
        reason: "path safety: no interception".into(),
    })
}
