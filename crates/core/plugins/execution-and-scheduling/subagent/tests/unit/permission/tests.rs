//! `permission::rewrite` 的行为：只把无人值守运行里的 `Ask` 改成拒绝。
//!
//! 监听登记与事件级行为由插件集成用例（`tests/plugin.rs`）覆盖：那里有真实 Cordis 上下文。这里只钉
//! 住纯函数的三条边界——只改 `Ask`、只改无人值守、拒绝载荷保留原原因并带上稳定分类码。

use super::*;

/// 一次询问结论：标题、消息与展示数据都不参与改写，只有原因要保留下来。
fn ask() -> DecisionRewriteValue {
    DecisionRewriteValue::Ask {
        title: "Confirm tool execution".to_owned(),
        message: "This operation requires your approval.".to_owned(),
        details: serde_json::Value::Null,
        reasons: vec!["mode: default".to_owned()],
    }
}

#[test]
fn an_unattended_ask_becomes_a_denial_that_keeps_the_reasons() {
    let DecisionRewriteValue::Deny { reasons, code } = rewrite(ask(), true) else {
        panic!("an unattended ask is denied");
    };
    assert_eq!(
        reasons,
        ["mode: default".to_owned(), DENIED_REASON.to_owned()],
        "the original reasons are kept and the policy reason is appended"
    );
    assert_eq!(
        code.as_deref(),
        Some(DENIAL_CODE),
        "the denial carries the stable policy code"
    );
}

#[test]
fn a_supervised_ask_is_kept() {
    assert_eq!(
        rewrite(ask(), false),
        ask(),
        "a session that can answer waits for the approval"
    );
}

#[test]
fn an_allow_or_a_deny_is_never_rewritten() {
    let allow = DecisionRewriteValue::Allow {
        reasons: vec!["rule: allow".to_owned()],
    };
    assert_eq!(
        rewrite(allow.clone(), true),
        allow,
        "an explicit allow wins over the unattended policy"
    );
    let deny = DecisionRewriteValue::Deny {
        reasons: vec!["mode: plan".to_owned()],
        code: Some("mode_denied".to_owned()),
    };
    assert_eq!(
        rewrite(deny.clone(), true),
        deny,
        "an existing denial keeps its own code and reasons"
    );
}
