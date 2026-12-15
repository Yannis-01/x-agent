//! 超限恢复落盘的单元测试：从旧到新落盘、把当前轮排除在外、保护最近几组、跳过已落盘与过短的
//! 结果，以及落盘后消息里只留预览与文件路径。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use context_management_contracts::ToolCallId;
use context_management_contracts::session::service::{SessionMediaService, SessionService};
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock,
};
use core_contracts::SessionId;

use super::*;
use crate::codeagent::session_media::session_media::SessionMedia;
use crate::support;

const SID: &str = "22222222-2222-4222-8222-222222222222";
/// 明显长于落盘预览的结果长度。
const LONG: usize = 6_000_usize;

struct Fixture {
    persist: ContextPersist,
    session: support::FakeSession,
    /// 当前用户消息的标识。
    current: MessageId,
    /// 媒体目录所在的配置目录。
    home: PathBuf,
}

fn tool_message(id: &str, units: usize) -> Message {
    let tool_use_id = ToolCallId::new(id.to_owned());
    let mut body = ConversationMessage::new(vec![
        MessageBlock::ToolUse {
            id: tool_use_id.clone(),
            name: "Bash".to_owned(),
            input: serde_json::json!({ "command": "ls" }),
        },
        MessageBlock::ToolResult {
            tool_use_id,
            content: serde_json::Value::String("x".repeat(units)),
            is_error: false,
        },
    ]);
    body.head.id = MessageId(id.to_owned());
    Message::Assistant(body)
}

/// 会话 `[t0, t1, 当前用户消息, t2, t3]`：两组在当前轮以前，两组在当前轮里。
fn fixture() -> Fixture {
    let tempdir = tempfile::tempdir().expect("config home");
    let home = tempdir.path().to_path_buf();
    // 媒体文件在断言之前必须一直存在：临时目录保留到进程结束。
    std::mem::forget(tempdir);
    std::fs::create_dir_all(home.join("projects").join("project").join(SID))
        .expect("session directory");
    let session = support::FakeSession::new();
    session.register(&SessionId::from(SID));
    let current = support::user_message("current", "请继续");
    let current_id = current.head().id.clone();
    session.set_messages(vec![
        tool_message("t0", LONG),
        tool_message("t1", LONG),
        current,
        tool_message("t2", LONG),
        tool_message("t3", LONG),
    ]);
    let persist = ContextPersist::new(Some(Arc::new(SessionMediaService {
        api: Box::new(SessionMedia::new(home.clone()).expect("session media")),
    })))
    .with_session(Arc::new(SessionService {
        api: Box::new(session.clone()),
    }));
    Fixture {
        persist,
        session,
        current: current_id,
        home,
    }
}

fn run<F: Future<Output = ()>>(future: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(future);
}

/// 各条工具结果是否已落盘（内容以 `<persisted-output>` 开头），按消息顺序。
fn persisted_flags(session: &support::FakeSession) -> Vec<bool> {
    session
        .messages_snapshot()
        .iter()
        .filter(|message| matches!(message, Message::Assistant(_)))
        .map(|message| {
            message.blocks().iter().any(|block| match block {
                MessageBlock::ToolResult { content, .. } => content
                    .as_str()
                    .is_some_and(|text| text.starts_with(PERSISTED_OUTPUT_PREFIX)),
                _ => false,
            })
        })
        .collect()
}

fn first_result_text(session: &support::FakeSession) -> String {
    match &session.messages_snapshot()[0].blocks()[1] {
        MessageBlock::ToolResult { content, .. } => content.as_str().unwrap_or_default().to_owned(),
        _ => String::new(),
    }
}

/// 目录下的文件总数。
fn count_files(root: &Path) -> usize {
    std::fs::read_dir(root)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| {
                    if entry.path().is_dir() {
                        count_files(&entry.path())
                    } else {
                        1_usize
                    }
                })
                .sum()
        })
        .unwrap_or(0_usize)
}

/// UT for 当前轮以前优先：只落盘指定消息之前的结果，最近的两组保持原样。
#[test]
fn persists_results_before_the_current_turn_first() {
    run(async {
        let fixture = fixture();

        let count = fixture
            .persist
            .persist_for_recovery(&SessionId::from(SID), Some(&fixture.current), 2_usize)
            .await;

        assert_eq!(count, 2_u32);
        assert_eq!(
            persisted_flags(&fixture.session),
            vec![true, true, false, false]
        );
    });
}

/// UT for 落盘幂等：已落盘的结果不再重复落盘。
#[test]
fn persisted_results_are_skipped_on_the_next_call() {
    run(async {
        let fixture = fixture();
        let again = fixture.persist.clone();
        let first = fixture
            .persist
            .persist_for_recovery(&SessionId::from(SID), Some(&fixture.current), 2_usize)
            .await;
        let second = again
            .persist_for_recovery(&SessionId::from(SID), Some(&fixture.current), 2_usize)
            .await;

        assert_eq!((first, second), (2_u32, 0_u32));
    });
}

/// UT for 继续裁剪：不限定范围时连当前轮里较早的结果也落盘，最近一组始终保留，用户消息不动。
#[test]
fn without_a_limit_the_current_turn_is_trimmed_except_recent_groups() {
    run(async {
        let fixture = fixture();

        let count = fixture
            .persist
            .persist_for_recovery(&SessionId::from(SID), None, 1_usize)
            .await;

        assert_eq!(count, 3_u32);
        assert_eq!(
            persisted_flags(&fixture.session),
            vec![true, true, true, false]
        );
        assert!(matches!(
            fixture.session.messages_snapshot()[2],
            Message::User(_)
        ));
    });
}

/// UT for 保护范围可调：不保护任何一组时四组全部落盘。
#[test]
fn keep_recent_decides_how_many_groups_stay() {
    run(async {
        let fixture = fixture();

        let count = fixture
            .persist
            .persist_for_recovery(&SessionId::from(SID), None, 0_usize)
            .await;

        assert_eq!(count, 4_u32);
        assert_eq!(
            persisted_flags(&fixture.session),
            vec![true, true, true, true]
        );
    });
}

/// UT for 过短的结果不落盘：落盘后不会让上下文变小，原文保留。
#[test]
fn short_results_are_left_alone() {
    run(async {
        let fixture = fixture();
        fixture
            .session
            .set_messages(vec![tool_message("t0", 100_usize)]);

        let count = fixture
            .persist
            .persist_for_recovery(&SessionId::from(SID), None, 0_usize)
            .await;

        assert_eq!(count, 0_u32);
        assert_eq!(first_result_text(&fixture.session).len(), 100_usize);
    });
}

/// UT for 落盘后消息里只留预览与文件路径，原文写进会话媒体目录。
#[test]
fn persisted_result_keeps_preview_and_file_path() {
    run(async {
        let fixture = fixture();
        fixture.session.set_messages(vec![tool_message("t0", LONG)]);

        let count = fixture
            .persist
            .persist_for_recovery(&SessionId::from(SID), None, 0_usize)
            .await;

        let text = first_result_text(&fixture.session);
        assert_eq!(count, 1_u32);
        assert!(text.starts_with(PERSISTED_OUTPUT_PREFIX));
        assert!(text.len() < LONG);
        assert_eq!(count_files(&fixture.home.join("projects")), 1_usize);
    });
}

/// UT for 媒体服务缺席：不写会话、返回 0 条。
#[test]
fn missing_media_service_persists_nothing() {
    run(async {
        let session = support::FakeSession::new();
        session.register(&SessionId::from(SID));
        session.set_messages(vec![tool_message("t0", LONG)]);
        let persist = ContextPersist::new(None).with_session(Arc::new(SessionService {
            api: Box::new(session.clone()),
        }));

        let count = persist
            .persist_for_recovery(&SessionId::from(SID), None, 0_usize)
            .await;

        assert_eq!(count, 0_u32);
        assert_eq!(first_result_text(&session).len(), LONG);
    });
}
