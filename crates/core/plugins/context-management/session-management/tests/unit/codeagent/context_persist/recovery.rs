//! 超限恢复裁剪的单元测试：按预算从旧到新落盘、把当前轮排除在外、保护最近几组、文本结果换成
//! 不带预览的引用、图片结果落盘为会话媒体。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use context_management_contracts::ToolCallId;
use context_management_contracts::session::service::{SessionMediaService, SessionService};
use context_management_contracts::session::{
    ConversationMessage, ConversationMessageExt, Message, MessageBlock,
};
use core_contracts::SessionId;
use serde_json::{Value, json};

use super::*;
use crate::codeagent::session_media::session_media::SessionMedia;
use crate::support;

const SID: &str = "22222222-2222-4222-8222-222222222222";
/// 一条 6000 字符的 `x` 结果：预估约 1500 token。
const LONG: usize = 6_000_usize;
/// 预算充足：所有可裁剪的结果都会落盘。
const UNLIMITED: u64 = u64::MAX;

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
            input: json!({ "command": "ls" }),
        },
        MessageBlock::ToolResult {
            tool_use_id,
            content: Value::String("x".repeat(units)),
            is_error: false,
        },
    ]);
    body.head.id = MessageId(id.to_owned());
    Message::Assistant(body)
}

/// 带图片的结果：块数组里先有一条文本，再是给出的 `(媒体类型, base64 数据)` 图片。
fn image_message(id: &str, images: &[(&str, &str)]) -> Message {
    let tool_use_id = ToolCallId::new(id.to_owned());
    let mut blocks = vec![json!({ "type": "text", "text": "screenshot taken" })];
    blocks.extend(images.iter().map(|(mime, data)| {
        json!({ "type": "image", "source": { "type": "base64", "media_type": mime, "data": data } })
    }));
    let mut body = ConversationMessage::new(vec![
        MessageBlock::ToolUse {
            id: tool_use_id.clone(),
            name: "Screenshot".to_owned(),
            input: json!({}),
        },
        MessageBlock::ToolResult {
            tool_use_id,
            content: Value::Array(blocks),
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
    Fixture {
        persist: persist_with(&home, &session),
        session,
        current: current_id,
        home,
    }
}

fn persist_with(home: &Path, session: &support::FakeSession) -> ContextPersist {
    ContextPersist::new(Some(Arc::new(SessionMediaService {
        api: Box::new(SessionMedia::new(home.to_path_buf()).expect("session media")),
    })))
    .with_session(Arc::new(SessionService {
        api: Box::new(session.clone()),
    }))
}

fn run<F: Future<Output = ()>>(future: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(future);
}

fn sid() -> SessionId {
    SessionId::from(SID)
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

/// 第一条消息的工具结果块数组。
fn first_result_blocks(session: &support::FakeSession) -> Vec<Value> {
    match &session.messages_snapshot()[0].blocks()[1] {
        MessageBlock::ToolResult { content, .. } => content.as_array().cloned().unwrap_or_default(),
        _ => Vec::new(),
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
            .persist_for_recovery(&sid(), Some(&fixture.current), 2_usize, UNLIMITED)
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
            .persist_for_recovery(&sid(), Some(&fixture.current), 2_usize, UNLIMITED)
            .await;
        let second = again
            .persist_for_recovery(&sid(), Some(&fixture.current), 2_usize, UNLIMITED)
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
            .persist_for_recovery(&sid(), None, 1_usize, UNLIMITED)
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
            .persist_for_recovery(&sid(), None, 0_usize, UNLIMITED)
            .await;

        assert_eq!(count, 4_u32);
        assert_eq!(
            persisted_flags(&fixture.session),
            vec![true, true, true, true]
        );
    });
}

/// UT for 按预算裁剪：释放的预估 token 达到预算就停，下一次再从剩下的结果继续。
#[test]
fn stops_when_the_estimated_tokens_reach_the_budget() {
    run(async {
        let fixture = fixture();
        let budget = 2_u64 * estimate_token_count_local(&"x".repeat(LONG), None);

        let first = fixture
            .persist
            .persist_for_recovery(&sid(), None, 0_usize, budget)
            .await;
        let flags_after_first = persisted_flags(&fixture.session);
        let second = fixture
            .persist
            .persist_for_recovery(&sid(), None, 0_usize, budget)
            .await;

        assert_eq!((first, second), (2_u32, 2_u32));
        assert_eq!(flags_after_first, vec![true, true, false, false]);
        assert_eq!(persisted_flags(&fixture.session), vec![true; 4]);
    });
}

/// UT for 预算再小也要有进展：单条结果超出预算时仍然落盘这一条。
#[test]
fn takes_one_result_even_when_it_exceeds_the_budget() {
    run(async {
        let fixture = fixture();

        let count = fixture
            .persist
            .persist_for_recovery(&sid(), None, 0_usize, 1_u64)
            .await;

        assert_eq!(count, 1_u32);
        assert_eq!(
            persisted_flags(&fixture.session),
            vec![true, false, false, false]
        );
    });
}

/// UT for 引用不带预览：只留原始大小与路径，原文写进会话媒体目录。
#[test]
fn reference_carries_size_and_path_but_no_preview() {
    run(async {
        let fixture = fixture();
        fixture.session.set_messages(vec![tool_message("t0", LONG)]);

        let count = fixture
            .persist
            .persist_for_recovery(&sid(), None, 0_usize, UNLIMITED)
            .await;

        let text = first_result_text(&fixture.session);
        assert_eq!(count, 1_u32);
        assert!(text.starts_with(PERSISTED_OUTPUT_PREFIX));
        assert!(text.contains(&format!("({LONG} characters)")));
        assert!(text.contains("saved to: "));
        assert!(!text.contains("Preview"));
        assert!(!text.contains(&"x".repeat(64_usize)));
        assert_eq!(count_files(&fixture.home.join("projects")), 1_usize);
    });
}

/// UT for 引用里的路径用正斜杠：反斜杠进模型请求的 JSON 后会被转义，模型照抄回工具参数时
/// 多转义或少转义都会读不到文件（落盘目录固定含 `\tool_result-…`，少转义时 `\t` 成了制表符）。
#[test]
fn reference_path_uses_forward_slashes_and_points_to_the_file() {
    run(async {
        let fixture = fixture();
        fixture.session.set_messages(vec![tool_message("t0", LONG)]);

        fixture
            .persist
            .persist_for_recovery(&sid(), None, 0_usize, UNLIMITED)
            .await;

        let path = reference_path(&first_result_text(&fixture.session));
        assert!(!path.contains('\\'), "reference path: {path}");
        assert!(Path::new(&path).is_file(), "reference path: {path}");
    });
}

/// 引用块里 `saved to:` 之后、换行之前的路径。
fn reference_path(block: &str) -> String {
    block
        .split("saved to: ")
        .nth(1)
        .and_then(|rest| rest.split('\n').next())
        .expect("reference path")
        .to_owned()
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
            .persist_for_recovery(&sid(), None, 0_usize, UNLIMITED)
            .await;

        assert_eq!(count, 0_u32);
        assert_eq!(first_result_text(&fixture.session).len(), 100_usize);
    });
}

/// UT for 图片也裁：结果里的图片块落盘为会话媒体并换成引用，同一结果里的文本块与顺序保留。
#[test]
fn image_blocks_are_replaced_by_references() {
    run(async {
        let fixture = fixture();
        let png = base64::engine::general_purpose::STANDARD.encode([0x89_u8, 0x50, 0x4E, 0x47]);
        fixture.session.set_messages(vec![
            image_message(
                "t0",
                &[("image/png", png.as_str()), ("image/jpeg", "/9j/2Q==")],
            ),
            tool_message("t1", LONG),
        ]);

        let count = fixture
            .persist
            .persist_for_recovery(&sid(), None, 0_usize, UNLIMITED)
            .await;

        let blocks = first_result_blocks(&fixture.session);
        assert_eq!(count, 3_u32);
        assert_eq!(
            blocks[0],
            json!({ "type": "text", "text": "screenshot taken" })
        );
        assert!(
            blocks[1]["text"]
                .as_str()
                .is_some_and(|text| text.contains("image/png") && text.contains("saved to: "))
        );
        assert!(
            blocks[2]["text"]
                .as_str()
                .is_some_and(|text| text.contains("image/jpeg"))
        );
        assert!(
            blocks[1]["text"]
                .as_str()
                .is_some_and(|text| text.starts_with(PERSISTED_OUTPUT_PREFIX))
        );
        assert_eq!(count_files(&fixture.home.join("projects")), 3_usize);
    });
}

/// UT for 解不出的图片不裁：base64 数据无效时保留原块，其余结果照常落盘。
#[test]
fn undecodable_images_are_left_alone() {
    run(async {
        let fixture = fixture();
        fixture.session.set_messages(vec![image_message(
            "t0",
            &[("image/png", "%%%not-base64%%%")],
        )]);

        let count = fixture
            .persist
            .persist_for_recovery(&sid(), None, 0_usize, UNLIMITED)
            .await;

        let blocks = first_result_blocks(&fixture.session);
        assert_eq!(count, 0_u32);
        assert_eq!(blocks[1]["type"], "image");
    });
}

/// UT for 媒体服务缺席：不写会话、返回 0 条。
#[test]
fn missing_media_service_persists_nothing() {
    run(async {
        let session = support::FakeSession::new();
        session.register(&sid());
        session.set_messages(vec![tool_message("t0", LONG)]);
        let persist = ContextPersist::new(None).with_session(Arc::new(SessionService {
            api: Box::new(session.clone()),
        }));

        let count = persist
            .persist_for_recovery(&sid(), None, 0_usize, UNLIMITED)
            .await;

        assert_eq!(count, 0_u32);
        assert_eq!(first_result_text(&session).len(), LONG);
    });
}
