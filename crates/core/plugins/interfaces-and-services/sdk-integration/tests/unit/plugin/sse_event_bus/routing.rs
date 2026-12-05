//! 全局直通白名单锁死：v1 出口兼容全集不可收缩。

use super::GLOBAL_EVENT_TYPES;

#[test]
fn global_event_types_keep_v1_egress_contract() {
    const V1_EGRESS: [&str; 20] = [
        "team.member.status.changed",
        "team.member.mode.changed",
        "team.member.terminated",
        "team.deleted",
        "installation.updated",
        "plugin.list.changed",
        "plugin.added",
        "plugin.removed",
        "mcp.tools.changed",
        "global.config.updated",
        "server.instance.disposed",
        "server.reloaded",
        "tui.prompt.inject_request",
        "tui.prompt.append_request",
        "session.aborted_silent",
        "lsp.updated",
        "component.status.updated",
        "permission.asked",
        "question.asked",
        "permission.timeout",
    ];
    let head: Vec<&str> = GLOBAL_EVENT_TYPES.iter().copied().take(20).collect();
    assert_eq!(head, V1_EGRESS, "v1 出口兼容全集不可收缩");
    let lifecycle: Vec<&str> = GLOBAL_EVENT_TYPES.iter().copied().skip(20).collect();
    assert_eq!(
        lifecycle,
        [
            "session.created",
            "session.updated",
            "session.archived",
            "session.restored",
            "session.deleted",
            "session.next.deleted",
            "permission.replied",
            "permission.mode_changed",
            "permission.rules_updated",
        ],
        "本系统新增的类型只增不减"
    );
}
