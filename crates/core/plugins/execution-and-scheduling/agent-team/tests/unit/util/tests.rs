//! `util` 纯函数的行为钉子：与 `subagent` 侧同名实现共用同一组断言形状（防漂移）。

use super::*;

#[test]
fn truncate_tail_keeps_the_tail_and_counts_chars() {
    // 未截断：原样返回，连省略号都不加。
    assert_eq!(truncate_tail("short", 10), "short");
    // 截断：保留尾部，省略号计入上限，结果正好是 limit 个字符。
    assert_eq!(truncate_tail("0123456789A", 5), "…789A");
    assert_eq!(truncate_tail("0123456789A", 5).chars().count(), 5);
    // 多字节字符按字符截，不产生无效 UTF-8。
    assert_eq!(truncate_tail("一二三四五六七", 4), "…五六七");
    assert_eq!(truncate_tail("一二三四五六七", 4).chars().count(), 4);
    // limit 为 0：连省略号都放不下。
    assert_eq!(truncate_tail("anything", 0), "");
}

#[test]
fn permission_mode_maps_api_and_snake_case_names_and_rejects_unknown() {
    assert_eq!(
        permission_mode(Some("default")),
        Some(PermissionMode::Default)
    );
    assert_eq!(permission_mode(Some("plan")), Some(PermissionMode::Plan));
    assert_eq!(
        permission_mode(Some("accept_edits")),
        Some(PermissionMode::AcceptEdits)
    );
    assert_eq!(
        permission_mode(Some("dont_ask")),
        Some(PermissionMode::DontAsk)
    );
    assert_eq!(
        permission_mode(Some("bypass_permissions")),
        Some(PermissionMode::BypassPermissions)
    );
    // 接口层用 camelCase；两套写法必须落到同一个模式，否则成员会话会退回默认模式。
    assert_eq!(
        permission_mode(Some("acceptEdits")),
        Some(PermissionMode::AcceptEdits)
    );
    assert_eq!(
        permission_mode(Some("dontAsk")),
        Some(PermissionMode::DontAsk)
    );
    assert_eq!(
        permission_mode(Some("bypassPermissions")),
        Some(PermissionMode::BypassPermissions)
    );
    assert_eq!(permission_mode(Some("auto")), Some(PermissionMode::Auto));
    // 缺省交给会话默认模式；不认识的名称不猜。
    assert_eq!(permission_mode(None), None);
    assert_eq!(permission_mode(Some("unknown-mode")), None);
}

#[test]
fn the_wakeup_summary_limit_is_pinned() {
    // 与 subagent 侧同名常量同值：唤醒链路两侧的摘要上限一致。
    assert_eq!(WAKEUP_SUMMARY_MAX_CHARS, 120);
}
