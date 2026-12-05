use crate::{Auth, Capability, Contract, RequestType, Response, Schema};
use core_wire::requests::worktree::WorktreeExitBody;
use core_wire::responses::worktree::WorktreeExitResponse200;

/// `POST /worktree/exit` — 退出 worktree 会话，支持 keep（保留）和 remove（删除）两种模式。
pub const WORKTREE_EXIT: Contract = Contract {
    id: "worktree.exit",
    visibility: "internal",
    clientMethod: None,
    requestType: RequestType::json::<WorktreeExitBody>("WorktreeExitBody", true),
    responseType: "WorktreeExitResponse",
    method: "POST",
    path: "/worktree/exit",
    tags: &["worktree"],
    summary: "退出 worktree 会话，支持 keep（保留）和 remove（删除）两种模式",
    description: None,
    auth: Auth {
        kind: "scope",
        scope: Some("worktrees:write"),
    },
    paramsSchema: None,
    querySchema: None,
    response: Response {
        kind: "json",
        status: 200,
        description: "退出操作结果（包含恢复的原始目录、worktree 路径等信息）",
        schema: Some(Schema::derived::<WorktreeExitResponse200>()),
    },
    capability: Capability {
        resource: "worktree",
        action: "exit",
    },
};
