use crate::{Auth, Body, Response, SdkContract};
use core_wire::requests::worktree::WorktreeExitBody;
use core_wire::responses::worktree::WorktreeExitResponse200;

/// `POST /worktree/exit` — 退出 worktree 会话，支持 keep（保留）和 remove（删除）两种模式。
pub const WORKTREE_EXIT: SdkContract = SdkContract::v2("worktree.exit")
    .post("/worktree/exit")
    .internal()
    .auth(Auth::scope("worktrees:write"))
    .body(Body::required_json::<WorktreeExitBody>("WorktreeExitBody"))
    .tags(&["worktree"])
    .summary("退出 worktree 会话，支持 keep（保留）和 remove（删除）两种模式")
    .returns(Response::json::<WorktreeExitResponse200>(
        200,
        "WorktreeExitResponse",
        "退出操作结果（包含恢复的原始目录、worktree 路径等信息）",
    ));
