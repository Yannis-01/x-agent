//! 通知文本的组装：只带任务事实，空字段省略，摘要超长保留尾部。

use super::{SUMMARY_LIMIT, clipped_summary, notification_text};
use codeagent_plugin_task_jobs::plugin::jobs::TaskNotificationProperties;

/// 一条字段齐全的完成通知。
fn completed() -> TaskNotificationProperties {
    TaskNotificationProperties {
        session_id: "session-1".into(),
        task_id: "task_1".into(),
        tool_use_id: Some("toolu_1".into()),
        status: "completed".into(),
        output_file: "C:/tmp/task_1.out".into(),
        summary: "审查完成，发现 3 个问题".into(),
        usage: None,
        foreground: None,
        cancelled: None,
        attributes: [(String::from("agent_type"), serde_json::json!("subagent"))]
            .into_iter()
            .collect(),
        routing: Default::default(),
    }
}

/// 文本带编号、终态、形态、摘要与输出位置，不重复工具调用标识。
#[test]
fn text_carries_the_task_facts() {
    let text = notification_text(&completed());
    assert_eq!(
        text,
        "[task.notification] task task_1 status=completed\n\
         agent_type: subagent\n\
         summary:\n\
         审查完成，发现 3 个问题\n\
         output_file: C:/tmp/task_1.out"
    );
    assert!(
        !text.contains("toolu_1"),
        "the tool use id stays on the wire"
    );
}

/// 用户终止写进正文；没有形态与输出文件的失败通知只剩最小事实。
#[test]
fn cancelled_failures_carry_the_user_marker_only() {
    let mut properties = completed();
    properties.attributes.clear();
    properties.status = "stopped".into();
    properties.output_file = String::new();
    properties.summary = String::new();
    properties.cancelled = Some(true);
    assert_eq!(
        notification_text(&properties),
        "[task.notification] task task_1 status=stopped\n\
         cancelled_by_user: true\n\
         summary:\n\
         (no summary)"
    );
}

/// 空形态不写成空行；系统清理（`cancelled` 缺省）不冒充用户终止。
#[test]
fn empty_agent_type_and_system_stop_stay_minimal() {
    let mut properties = completed();
    properties
        .attributes
        .insert(String::from("agent_type"), serde_json::json!(""));
    properties.cancelled = Some(false);
    let text = notification_text(&properties);
    assert!(!text.contains("agent_type"));
    assert!(!text.contains("cancelled_by_user"));
}

/// 超长摘要保留尾部并标注截断，字符数不超过上限加标注。
#[test]
fn long_summaries_keep_their_tail() {
    let summary = "头部无关内容".repeat(1_000);
    let clipped = clipped_summary(&summary);
    assert!(clipped.starts_with("(truncated to the last 4000 characters)\n"));
    let tail = clipped
        .split_once('\n')
        .expect("the marker is its own line")
        .1;
    assert_eq!(tail.chars().count(), SUMMARY_LIMIT);
    assert!(summary.ends_with(tail), "the tail is what a failure needs");
}
