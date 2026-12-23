//! 用户用 `@` 指定子代理时的直接派发：输入的判断、派发请求的内容，以及告诉模型的文字。

use agent_runtime_contracts::execution_and_scheduling::AgentContext;
use codeagent_plugin_extension_context::agent_mention::Dispatcher;
use codeagent_plugin_extension_context::agent_mention::{
    DISPATCH_TOOL, Invocations, MAX_RESULT_CHARS, Outcome, Reason, Request, attachment, invoke_for,
    request,
};
use codeagent_plugin_subagent_management::{AgentCatalog, SubagentConfig};
use context_management_contracts::session::ConversationMessageExt as _;
use context_management_contracts::session::{
    ConversationMessage, Message, MessageBlock, MessageHead, MessageHeadExt, MessageId,
};
use core_contracts::{AgentId, SessionId};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use subagent_contracts::SubagentError;
use subagent_contracts::TaskId;
use subagent_contracts::subagent::{
    BackgroundResult, BoxFuture, CallerContext, DispatchInput, DispatchResult, ResultOwner,
    SyncResult,
};
use subagent_management_contracts::SubagentCatalogService;
use tempfile::TempDir;

fn write_agent(root: &std::path::Path, name: &str, description: &str, mode: &str) {
    std::fs::create_dir_all(root).unwrap();
    let mode = if mode.is_empty() {
        String::new()
    } else {
        format!("mode: {mode}\n")
    };
    std::fs::write(
        root.join(format!("{name}.md")),
        format!("---\nname: {name}\n{mode}description: {description}\n---\nYou work.\n"),
    )
    .unwrap();
}

/// 一个子代理目录：`code-reviewer`、`test-writer`，以及一个不能派发的 `lead`。
/// 名称不与内置子代理重名：内置定义优先于同名文件。
fn catalogue() -> (TempDir, SubagentCatalogService) {
    let directory = TempDir::new().unwrap();
    let agents = directory.path().join("agents");
    write_agent(&agents, "code-reviewer", "Reviews changes", "");
    write_agent(&agents, "test-writer", "Writes tests", "");
    write_agent(&agents, "lead", "Leads the team", "primary");
    let catalogue = SubagentCatalogService::new(AgentCatalog::load(&SubagentConfig::new(
        &agents,
        directory.path().join("unused-project-agents"),
    )));
    (directory, catalogue)
}

fn user(id: &str, text: &str) -> Message {
    let mut body = ConversationMessage::new(vec![MessageBlock::Text {
        text: text.to_owned(),
    }]);
    body.head = MessageHead {
        id: MessageId(id.to_owned()),
        ..MessageHead::new()
    };
    Message::User(body)
}

/// 运行时在一次循环开始时发出的实例配置；`parent` 为 `None` 时表示主会话的代理。
fn agent_context(session: &str, parent: Option<&str>) -> AgentContext {
    serde_json::from_value(serde_json::json!({
        "identity": {
            "runtime_id": "runtime",
            "session_id": session,
            "agent_instance_id": "instance",
        },
        "generation": 1,
        "agent_id": "agent",
        "parent_agent_id": parent,
        "agent_name": "main",
        "agent_type": "",
        "system_prompt": "",
        "presenter": { "skills": [] },
    }))
    .unwrap()
}

/// 派发替身预先准备的回答。
#[derive(Clone)]
enum Reply {
    /// 同步执行结束，`Some` 是最终回复。
    Sync(Option<String>),
    /// 交给后台任务运行。
    Background(&'static str),
    /// 派发模块拒绝。
    Refused,
}

/// 记录收到的派发请求，并给出预设回答的派发替身。
struct FakeDispatcher {
    calls: Mutex<Vec<(DispatchInput, CallerContext)>>,
    reply: Mutex<Reply>,
}

impl FakeDispatcher {
    fn new(reply: Reply) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            reply: Mutex::new(reply),
        }
    }

    fn calls(&self) -> Vec<(DispatchInput, CallerContext)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Dispatcher for FakeDispatcher {
    fn dispatch<'a>(
        &'a self,
        input: DispatchInput,
        caller: CallerContext,
    ) -> BoxFuture<'a, Result<DispatchResult, SubagentError>> {
        self.calls.lock().unwrap().push((input, caller));
        let reply = self.reply.lock().unwrap().clone();
        Box::pin(async move {
            Ok(match reply {
                Reply::Sync(content) => DispatchResult::Sync(SyncResult {
                    content,
                    ..SyncResult::default()
                }),
                Reply::Background(task) => DispatchResult::Background(BackgroundResult {
                    agent_id: AgentId::new("agent-1"),
                    description: String::new(),
                    task_prompt: String::new(),
                    output_path: Some(PathBuf::new()),
                    result_owner: ResultOwner::Parent,
                    task_id: Some(TaskId::new(task)),
                }),
                Reply::Refused => return Err(SubagentError::BackgroundUnavailable),
            })
        })
    }
}

/// 一条带任务的用户消息：请 `code-reviewer` 审查这次改动。
fn review_request() -> Message {
    user("m-1", "请让 @\"code-reviewer (agent)\" 审查这次改动。")
}

/// 发起调用的会话的工作目录，测试里用它检查派发请求是否带上了目录。
macro_rules! directory {
    () => {
        Some(Path::new(r"D:\user\project"))
    };
}

/// 派发服务没有挂载时，这次请求里告诉模型的文字。
async fn recorded_note(
    messages: &[Message],
    session: &str,
    catalogue: &SubagentCatalogService,
    invocations: &Invocations,
) -> Option<String> {
    attachment(
        messages,
        session,
        catalogue,
        None::<&FakeDispatcher>,
        invocations,
        directory!(),
    )
    .await
}

/// 派发服务已挂载时，这次请求里告诉模型的文字；需要时先发起派发。
async fn dispatching_note(
    messages: &[Message],
    session: &str,
    catalogue: &SubagentCatalogService,
    dispatcher: &FakeDispatcher,
    invocations: &Invocations,
) -> Option<String> {
    attachment(
        messages,
        session,
        catalogue,
        Some(dispatcher),
        invocations,
        directory!(),
    )
    .await
}

#[test]
fn a_reference_inserted_by_the_tui_together_with_a_task_is_dispatched_directly() {
    let (_directory, catalogue) = catalogue();
    assert_eq!(
        request("请让 @\"code-reviewer (agent)\" 审查这次改动。", &catalogue,),
        Request::Invoke(
            codeagent_plugin_extension_context::agent_mention::Invocation {
                name: "code-reviewer".to_owned(),
                description: "Reviews changes".to_owned(),
                task: "请让  审查这次改动。".to_owned(),
            }
        )
    );
}

#[test]
fn only_the_reference_inserted_by_the_tui_is_recognised() {
    let (_directory, catalogue) = catalogue();
    // 用户自己输入的 @ 可能是在引用文件，不当作子代理。
    assert_eq!(
        request("@code-reviewer 请审查这次改动", &catalogue),
        Request::Unrelated
    );
    // 重构前的产品的写法同样不处理。
    assert_eq!(
        request("@agent-code-reviewer 请审查", &catalogue),
        Request::Unrelated
    );
    // 带引号的文件路径不是子代理。
    assert_eq!(
        request("看看 @\"src/main.rs\"", &catalogue),
        Request::Unrelated
    );
    assert_eq!(
        request("请让 code-reviewer 审查这次改动", &catalogue),
        Request::Unrelated
    );
    assert_eq!(request("你好", &catalogue), Request::Unrelated);
}

#[test]
fn the_task_is_what_remains_after_the_reference_is_removed() {
    let (_directory, catalogue) = catalogue();
    let task_of = |text: &str| match request(text, &catalogue) {
        Request::Invoke(invocation) => invocation.task,
        other => panic!("{text:?} is not dispatched: {other:?}"),
    };
    // 中文句子常常在引用后面直接写标点。
    assert_eq!(
        task_of("@\"code-reviewer (agent)\"，请审查这次改动。"),
        "请审查这次改动。"
    );
    assert_eq!(
        task_of("@\"code-reviewer (agent)\"：请审查这次改动"),
        "请审查这次改动"
    );
    // 引用也可以写在任务的后面或中间；它两侧原有的空白保持不变。
    assert_eq!(
        task_of("请审查这次改动 @\"code-reviewer (agent)\""),
        "请审查这次改动"
    );
    assert_eq!(
        task_of("请 @\"code-reviewer (agent)\" 审查这次改动，谢谢"),
        "请  审查这次改动，谢谢"
    );
    // 只写了引用，没有任务。
    assert_eq!(
        request("@\"code-reviewer (agent)\"", &catalogue),
        Request::Declined(Reason::NoTask("code-reviewer".to_owned()))
    );
}

#[test]
fn a_reference_that_cannot_be_dispatched_is_declined_with_a_reason() {
    let (_directory, catalogue) = catalogue();
    assert_eq!(
        request("请让 @\"release-manager (agent)\" 发版。", &catalogue),
        Request::Declined(Reason::Unknown("release-manager".to_owned()))
    );
    // 大小写写错，但只有一个定义与之对应：按那个定义的准确名称派发。
    assert_eq!(
        request("请让 @\"Code-Reviewer (agent)\" 审查。", &catalogue),
        Request::Invoke(
            codeagent_plugin_extension_context::agent_mention::Invocation {
                name: "code-reviewer".to_owned(),
                description: "Reviews changes".to_owned(),
                task: "请让  审查。".to_owned(),
            }
        )
    );
    // 名称存在，但不能作为子代理派发。
    assert_eq!(
        request("请让 @\"lead (agent)\" 安排工作。", &catalogue),
        Request::Declined(Reason::NotDispatchable("lead".to_owned()))
    );
    // 一次指定了两个子代理。
    assert_eq!(
        request(
            "让 @\"test-writer (agent)\" 写测试，再让 @\"code-reviewer (agent)\" 审查。",
            &catalogue,
        ),
        Request::Declined(Reason::Multiple(vec![
            "test-writer".to_owned(),
            "code-reviewer".to_owned()
        ]))
    );
}

#[tokio::test]
async fn the_dispatch_asks_for_the_named_subagent_and_leaves_the_way_of_running_to_the_dispatch_module()
 {
    let (_directory, catalogue) = catalogue();
    let dispatcher = FakeDispatcher::new(Reply::Sync(Some("done".to_owned())));
    let invocations = Invocations::default();
    let messages = [review_request()];

    assert!(
        invoke_for(
            &messages,
            "session-1",
            &catalogue,
            &dispatcher,
            &invocations,
            Some(Path::new(r"D:\user\project"))
        )
        .await
    );

    let calls = dispatcher.calls();
    assert_eq!(calls.len(), 1, "one dispatch for one user message");
    let (input, caller) = &calls[0];
    assert_eq!(input.agent_type.as_deref(), Some("code-reviewer"));
    assert_eq!(input.task_prompt, "请让  审查这次改动。");
    assert_eq!(input.description, "Reviews changes");
    // 运行方式不指定，由派发模块按定义决定。
    assert_eq!(input.run_mode, None);
    // 工作目录是发起调用的会话的目录：不带上它，子会话会落在服务进程的目录里。
    assert_eq!(input.cwd, Some(PathBuf::from(r"D:\user\project")));
    assert_eq!(input.tool_call, None);
    // 发起调用的是这个会话的主代理。
    assert_eq!(caller.session_id, SessionId::new("session-1"));
    assert_eq!(caller.agent_id, AgentId::new("session-1"));
    assert_eq!(caller.agent_type, None);
}

#[tokio::test]
async fn a_user_message_is_dispatched_once_and_main_sessions_are_told_apart() {
    let (_directory, catalogue) = catalogue();
    let dispatcher = FakeDispatcher::new(Reply::Sync(None));
    let invocations = Invocations::default();
    let messages = [user("m-0", "你好"), review_request()];

    // 运行时报告 session-1 的代理没有上级，它是主会话；session-2 的代理有上级，不是。
    invocations.observe(&agent_context("session-1", None));
    invocations.observe(&agent_context("session-2", Some("agent")));
    assert!(invocations.is_main("session-1"));
    assert!(!invocations.is_main("session-2"));
    // 没有收到过报告的会话不当作主会话。
    assert!(!invocations.is_main("session-3"));
    // 会话结束后记录被清除。
    invocations.forget("session-2");
    assert!(!invocations.is_main("session-2"));

    assert!(
        invoke_for(
            &messages,
            "session-1",
            &catalogue,
            &dispatcher,
            &invocations,
            directory!()
        )
        .await
    );
    // 同一条用户消息再次经过时，不再派发。
    assert!(
        !invoke_for(
            &messages,
            "session-1",
            &catalogue,
            &dispatcher,
            &invocations,
            directory!()
        )
        .await
    );
    assert_eq!(dispatcher.calls().len(), 1);

    // 新的一条用户消息可以再次派发。
    let next: Vec<Message> = messages
        .iter()
        .cloned()
        .chain([user("m-2", "再让 @\"test-writer (agent)\" 写测试")])
        .collect();
    assert!(
        invoke_for(
            &next,
            "session-1",
            &catalogue,
            &dispatcher,
            &invocations,
            directory!()
        )
        .await
    );
    assert_eq!(dispatcher.calls().len(), 2);
    assert_eq!(
        dispatcher.calls()[1].0.agent_type.as_deref(),
        Some("test-writer")
    );

    // 输入里没有可以派发的引用时不派发。
    let plain = [user("m-3", "请让 @\"nobody (agent)\" 做这件事")];
    assert!(
        !invoke_for(
            &plain,
            "session-1",
            &catalogue,
            &dispatcher,
            &invocations,
            directory!()
        )
        .await
    );
    assert!(
        !invoke_for(
            &[],
            "session-1",
            &catalogue,
            &dispatcher,
            &invocations,
            directory!()
        )
        .await
    );
    assert_eq!(dispatcher.calls().len(), 2);
}

#[tokio::test]
async fn the_outcome_follows_what_the_dispatch_module_returns() {
    let (_directory, catalogue) = catalogue();
    let messages = [review_request()];

    let long = "结".repeat(MAX_RESULT_CHARS + 40);
    for (reply, expected) in [
        (
            Reply::Sync(Some("done".to_owned())),
            Outcome::Finished {
                content: Some("done".to_owned()),
            },
        ),
        (Reply::Sync(None), Outcome::Finished { content: None }),
        (
            Reply::Sync(Some(long)),
            Outcome::Finished {
                content: Some(format!("{}…", "结".repeat(MAX_RESULT_CHARS - 1))),
            },
        ),
        (
            Reply::Background("task-7"),
            Outcome::Running {
                task_id: "task-7".to_owned(),
            },
        ),
        (
            Reply::Refused,
            Outcome::Failed {
                reason: SubagentError::BackgroundUnavailable.to_string(),
            },
        ),
    ] {
        let invocations = Invocations::default();
        let dispatcher = FakeDispatcher::new(reply);
        assert!(
            invoke_for(
                &messages,
                "session-1",
                &catalogue,
                &dispatcher,
                &invocations,
                directory!()
            )
            .await
        );
        assert_eq!(
            invocations.get("session-1", "m-1"),
            Some(("code-reviewer".to_owned(), expected))
        );
        // 记录只对应用户指定的那条消息和那个会话。
        assert_eq!(invocations.get("session-1", "m-0"), None);
        assert_eq!(invocations.get("session-2", "m-1"), None);
    }

    // 会话结束后记录被清除。
    let invocations = Invocations::default();
    let dispatcher = FakeDispatcher::new(Reply::Sync(None));
    invoke_for(
        &messages,
        "session-1",
        &catalogue,
        &dispatcher,
        &invocations,
        directory!(),
    )
    .await;
    invocations.forget("session-1");
    assert_eq!(invocations.get("session-1", "m-1"), None);
}

#[tokio::test]
async fn the_subagent_is_dispatched_while_the_request_is_assembled() {
    let (_directory, catalogue) = catalogue();
    let dispatcher = FakeDispatcher::new(Reply::Sync(Some("两处问题".to_owned())));
    let invocations = Invocations::default();
    let messages = [review_request()];

    // 第一次组装这条消息的请求：派发，并把结果交给模型。
    let note = attachment(
        &messages,
        "session-1",
        &catalogue,
        Some(&dispatcher),
        &invocations,
        directory!(),
    )
    .await
    .expect("the user named a subagent");
    assert!(note.contains("<result>\n两处问题\n</result>"), "{note}");
    assert!(note.contains("不要再次派发"), "{note}");
    assert_eq!(dispatcher.calls().len(), 1);

    // 同一轮里再次组装请求（例如工具调用之后）：结果照常告诉模型，但不再派发。
    let again = attachment(
        &messages,
        "session-1",
        &catalogue,
        Some(&dispatcher),
        &invocations,
        directory!(),
    )
    .await
    .expect("the user named a subagent");
    assert!(again.contains("<result>\n两处问题\n</result>"), "{again}");
    assert_eq!(dispatcher.calls().len(), 1);
}

#[tokio::test]
async fn the_model_is_told_what_happened_to_the_subagent_the_user_asked_for() {
    let (_directory, catalogue) = catalogue();
    let messages = [review_request()];
    let session = "session-1";
    macro_rules! text {
        ($invocations:expr) => {
            recorded_note(&messages, session, &catalogue, $invocations)
                .await
                .unwrap_or_default()
        };
    }

    // 在后台运行。
    let invocations = Invocations::default();
    invocations.record(
        session,
        "m-1",
        "code-reviewer".to_owned(),
        Outcome::Running {
            task_id: "task-3".to_owned(),
        },
    );
    let running = text!(&invocations);
    assert!(
        running.contains("它正在后台运行（任务 `task-3`）"),
        "{running}"
    );
    assert!(running.contains("不要再次派发"), "{running}");

    // 派发没有成功。
    invocations.record(
        session,
        "m-1",
        "code-reviewer".to_owned(),
        Outcome::Failed {
            reason: "too many subagents".to_owned(),
        },
    );
    let failed = text!(&invocations);
    assert!(failed.contains("但是没有成功"), "{failed}");
    assert!(
        failed.contains("<reason>\ntoo many subagents\n</reason>"),
        "{failed}"
    );
    assert!(!failed.contains("请调用 Agent 工具"), "{failed}");

    // 结束了但没有输出。
    invocations.record(
        session,
        "m-1",
        "code-reviewer".to_owned(),
        Outcome::Finished { content: None },
    );
    let empty = text!(&invocations);
    assert!(empty.contains("没有产生任何输出"), "{empty}");

    // 派发服务没有挂载：无法直接派发，提醒模型调用派发工具。
    let fallback = text!(&Invocations::default());
    assert!(fallback.contains("请调用 Agent 工具完成派发"), "{fallback}");
    assert!(
        fallback.contains("subagent_type 填写 `code-reviewer`"),
        "{fallback}"
    );

    // 记录对应的是更早的一条消息：这一条还没有处理。
    let earlier = Invocations::default();
    earlier.record(
        session,
        "m-0",
        "code-reviewer".to_owned(),
        Outcome::Finished { content: None },
    );
    assert!(text!(&earlier).contains("请调用 Agent 工具完成派发"));
}

#[tokio::test]
async fn the_model_is_told_why_a_reference_was_not_dispatched() {
    let (_directory, catalogue) = catalogue();
    let dispatcher = FakeDispatcher::new(Reply::Sync(None));
    macro_rules! text {
        ($input:expr) => {
            dispatching_note(
                &[user("m-1", $input)],
                "session-1",
                &catalogue,
                &dispatcher,
                &Invocations::default(),
            )
            .await
            .unwrap_or_default()
        };
    }

    assert!(text!("请让 @\"nobody (agent)\" 做这件事").contains("没有这个名称的子代理"));
    assert!(text!("请让 @\"lead (agent)\" 安排工作").contains("它不能作为子代理派发"));
    assert!(text!("@\"code-reviewer (agent)\"").contains("但没有说明要它做什么"));
    let many = text!("让 @\"test-writer (agent)\" 写测试，再让 @\"code-reviewer (agent)\" 审查。");
    assert!(many.contains("`test-writer`、`code-reviewer`"), "{many}");
    assert!(many.contains(DISPATCH_TOOL), "{many}");
    // 这些情况都没有派发。
    assert!(dispatcher.calls().is_empty());
}

#[tokio::test]
async fn nothing_is_added_when_the_user_did_not_name_a_subagent() {
    let (_directory, catalogue) = catalogue();
    let dispatcher = FakeDispatcher::new(Reply::Sync(None));
    macro_rules! text {
        ($messages:expr) => {
            dispatching_note(
                $messages,
                "session-1",
                &catalogue,
                &dispatcher,
                &Invocations::default(),
            )
            .await
        };
    }

    assert_eq!(text!(&[user("m-1", "你好")]), None);
    assert_eq!(text!(&[user("m-1", "@code-reviewer 请审查")]), None);
    // 只有更早的消息里指定了子代理，最后一条没有。
    let messages = [
        user("m-0", "让 @\"code-reviewer (agent)\" 审查"),
        user("m-1", "谢谢"),
    ];
    assert_eq!(text!(&messages), None);
    assert_eq!(text!(&[]), None);
    assert!(dispatcher.calls().is_empty());
}

#[test]
fn the_dispatch_tool_has_a_stable_name() {
    assert_eq!(DISPATCH_TOOL, "Agent");
}
