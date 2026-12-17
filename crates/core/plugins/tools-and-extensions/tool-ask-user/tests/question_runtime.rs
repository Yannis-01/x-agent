//! `AskUserQuestion` 在真实工具运行时上的往返：登记、校验拦截、同轮单例与作答回填。
//!
//! 工具由 `ToolRuntimeService` 登记并被运行时调用。执行体会停在“等待用户作答”上，
//! 此时从 HTTP 侧使用的同一个服务实例提交答复或拒绝，再断言运行时给出的最终结果——
//! 这就是“模型提问 → 用户作答 → 模型拿到结果”的完整链路。

#[path = "support/fixture.rs"]
mod support;

use codeagent_plugin_tool_ask_user::{
    ASK_USER_QUESTION_TOOL_NAME, AskUserQuestionConfig, AskUserQuestionService,
    AskUserQuestionToolPlugin,
};
use codeagent_plugin_tool_runtime::{ToolRuntimeHost, ToolRuntimeProviderPlugin};
use cordis_plugin_sdk::{PreparedPlugin, Runtime, ServiceVisibility, sdk::PropertyContextExt};
use core_contracts::{AgentId, CallContext, SessionId, ToolCallId, TurnId, WorkspaceId};
use serde_json::json;
use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};
use support::limits;
use tool_execution_contracts::*;

const VALID: &str = r#"{"questions":[{"question":"选哪个？","header":"选择","options":[{"label":"A","description":"选 A"},{"label":"B","description":"选 B"}]}]}"#;

struct Mounted {
    /// 持有运行时以维持插件生命周期；随测试进程结束一并释放。
    _runtime: Runtime,
    service: Arc<ToolRuntimeService>,
    authority: Arc<ToolAuthority>,
    questions: Arc<AskUserQuestionService>,
}

/// 挂载真实的工具运行时，再挂载问答插件；授权范围由这里交给插件。
async fn mount() -> Result<Mounted, Box<dyn std::error::Error>> {
    let authority = Arc::new(ToolAuthority::new());
    let host = Arc::new(
        ToolRuntimeHost::new(
            Arc::clone(&authority),
            limits(),
            tokio::runtime::Handle::current(),
            support::test_recorder(),
        )
        .unwrap(),
    );
    let runtime = Runtime::new(tokio::runtime::Handle::current());
    let root = runtime.context();
    root.spawn(PreparedPlugin::prepare(ToolRuntimeProviderPlugin, host).unwrap())
        .await
        .unwrap();
    let service = root
        .reflect()
        .get::<ToolRuntimeService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    root.spawn(PreparedPlugin::prepare(
        AskUserQuestionToolPlugin,
        AskUserQuestionConfig {
            tool_scope: Some(authority.root_scope()),
            origin: codeagent_plugin_tool_ask_user::QuestionOrigin {
                directory: "/work".to_owned(),
                owner_id: "alice".to_owned(),
            },
            ..Default::default()
        },
    )?)
    .await
    .unwrap();
    let questions = root
        .reflect()
        .get::<AskUserQuestionService>(ServiceVisibility::Published)
        .ok()
        .flatten()
        .unwrap();
    Ok(Mounted {
        _runtime: runtime,
        service,
        authority,
        questions,
    })
}

impl Mounted {
    /// 调用方是会话 s 的 alice，工作空间是 w。
    fn context(&self, turn: &str) -> ToolCallContext {
        let caller = self
            .authority
            .caller(
                AgentId::from("agent".to_owned()),
                SessionId::from("s".to_owned()),
                Vec::new(),
            )
            .unwrap();
        let access =
            ToolAccessPolicy::new(caller, self.authority.root_scope(), None, BTreeSet::new())
                .unwrap();
        let mut request = CallContext::new(
            "request".into(),
            "trace".into(),
            Instant::now() + Duration::from_secs(10),
            "alice".into(),
        );
        request.session_id = Some(SessionId::from("s".to_owned()));
        // 装配目录与调用上下文携带的会话目录不同，用来区分提问最终记在哪个目录下。
        request.turn_id = Some(TurnId::from(turn.to_owned()));
        ToolCallContext::new(request, access).unwrap()
    }

    fn call(&self, arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            call_id: ToolCallId::from("call-1".to_owned()),
            name: ToolName::new(ASK_USER_QUESTION_TOOL_NAME).unwrap(),
            arguments,
        }
    }

    /// 经运行时发起一次调用。准备阶段就被拦下的调用直接返回它的结果。
    async fn start(
        &self,
        arguments: serde_json::Value,
        turn: &str,
    ) -> Option<tool_execution_contracts::ToolPreparedCall> {
        match self
            .service
            .prepare(self.call(arguments), self.context(turn))
            .await
            .unwrap()
        {
            ToolPreparation::Ready(prepared) => Some(prepared),
            ToolPreparation::Finished(_) => None,
        }
    }

    /// 同 [`Self::context`]，并让运行时把会话目录冻结进这次调用。
    fn context_in_directory(&self, turn: &str, directory: &str) -> ToolCallContext {
        let context = self.context(turn);
        let mut request = context.request().clone();
        request.workspace_id = Some(WorkspaceId::new(directory.to_owned()));
        ToolCallContext::new(request, context.access().clone()).unwrap()
    }

    /// 发起一次调用，会话目录为 `directory`。
    async fn start_in(
        &self,
        arguments: serde_json::Value,
        turn: &str,
        directory: &str,
    ) -> Option<tool_execution_contracts::ToolPreparedCall> {
        match self
            .service
            .prepare(
                self.call(arguments),
                self.context_in_directory(turn, directory),
            )
            .await
            .unwrap()
        {
            ToolPreparation::Ready(prepared) => Some(prepared),
            ToolPreparation::Finished(_) => None,
        }
    }
}

/// 等到挂起表里出现一个提问，返回它的请求 ID。
async fn pending_request(questions: &AskUserQuestionService) -> String {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(pending) = questions.tool().store().list("alice", None, None).first() {
                return pending.id.clone();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn the_tool_is_registered_with_the_runtime() {
    let mounted = mount().await.unwrap();
    // 运行时认识这个工具：一份合法参数能通过准备阶段，而不是在准备阶段就被拒绝。
    assert!(
        mounted
            .start(serde_json::from_str(VALID).unwrap(), "turn-1")
            .await
            .is_some(),
        "the runtime must know the tool"
    );
    // 尚未调用执行体，因此没有任何提问被登记。
    assert!(mounted.questions.tool().store().is_empty());
}

#[tokio::test]
async fn an_invalid_form_is_rejected_before_any_question_is_asked() {
    let mounted = mount().await.unwrap();
    // 题量为 0：违反 schema 的 minItems，运行时在准备阶段就拒绝。
    assert!(
        mounted
            .start(json!({"questions": []}), "turn-1")
            .await
            .is_none()
    );
    // 题面重复：schema 合法但违反设计里的跨题唯一性，执行体拒绝且不登记挂起。
    let duplicated = json!({"questions": [
        {"question": "重复", "header": "一", "options": [{"label": "A", "description": "a"}]},
        {"question": "重复", "header": "二", "options": [{"label": "B", "description": "b"}]}
    ]});
    let prepared = mounted.start(duplicated, "turn-1").await.unwrap();
    let result = mounted.service.invoke(prepared).await.unwrap();
    // 工具运行时把非取消的执行失败收敛成带 `is_error` 的完成结果，让 after 出口
    // 仍能补充上下文；这里核对校验文案确实回到了模型侧。
    let Ok(ToolOutcome::Completed(failure)) = result.outcome() else {
        panic!("duplicated questions must complete with an error result");
    };
    assert!(failure.is_error);
    assert!(failure.content.contains("问题文本须跨题唯一"));
    assert!(mounted.questions.tool().store().is_empty());
}

/// 提问记在运行时冻结进调用的会话目录下，而不是装配方给出的进程目录。
///
/// 客户端答复时带的是会话目录，归属校验按目录字符串比较。两者不同时，答复会被
/// 当成别的目录下的提问而返回 404，等待方的工具调用因此一直停到超时。
#[tokio::test]
async fn a_question_is_owned_by_the_directory_of_its_call() {
    let mounted = mount().await.unwrap();
    let session_directory = if cfg!(windows) {
        "C:\\Users\\me\\project"
    } else {
        "/home/me/project"
    };
    let prepared = mounted
        .start_in(
            serde_json::from_str(VALID).unwrap(),
            "turn-1",
            session_directory,
        )
        .await
        .unwrap();
    let invoke = {
        let service = mounted.service.clone();
        tokio::spawn(async move { service.invoke(prepared).await.unwrap() })
    };
    let request_id = pending_request(&mounted.questions).await;
    let pending = mounted
        .questions
        .tool()
        .store()
        .pending(&request_id)
        .unwrap();
    assert_eq!(pending.directory, session_directory);
    assert_eq!(
        mounted
            .questions
            .tool()
            .store()
            .list("alice", None, Some("/work"))
            .len(),
        0,
        "the process directory must not own the question"
    );

    mounted
        .questions
        .tool()
        .reply(
            &request_id,
            vec![codeagent_plugin_tool_ask_user::QuestionAnswer {
                selected: vec!["A".to_owned()],
                custom: None,
            }],
        )
        .unwrap();
    let result = invoke.await.unwrap();
    let Ok(ToolOutcome::Completed(answer)) = result.outcome() else {
        panic!("the call must complete once the session-scoped reply arrives");
    };
    assert!(!answer.is_error, "{}", answer.content);
    assert!(answer.content.contains("A"), "{}", answer.content);
}

#[tokio::test]
async fn a_reply_completes_the_call_with_the_answer() {
    let mounted = mount().await.unwrap();
    let prepared = mounted
        .start(serde_json::from_str(VALID).unwrap(), "turn-1")
        .await
        .unwrap();
    let invoke = {
        let service = mounted.service.clone();
        tokio::spawn(async move { service.invoke(prepared).await.unwrap() })
    };
    let request_id = pending_request(&mounted.questions).await;
    // 提问归到装配方给出的工作目录：调用上下文里没有工作区，也不该影响它。
    let pending = mounted
        .questions
        .tool()
        .store()
        .pending(&request_id)
        .unwrap();
    assert_eq!(pending.directory, "/work");
    assert_eq!(pending.owner_id, "alice");
    mounted
        .questions
        .tool()
        .reply(
            &request_id,
            vec![codeagent_plugin_tool_ask_user::QuestionAnswer {
                selected: vec!["B".to_owned()],
                custom: Some("补充说明".to_owned()),
            }],
        )
        .unwrap();

    let result = tokio::time::timeout(Duration::from_secs(3), invoke)
        .await
        .unwrap()
        .unwrap();
    let Ok(ToolOutcome::Completed(tool)) = result.outcome() else {
        panic!("expected a completed result, got {:?}", result.outcome());
    };
    let structured = tool.structured.as_ref().unwrap();
    assert_eq!(structured["answers"]["选哪个？"], "B,补充说明");
    assert_eq!(structured["annotations"]["选哪个？"], "补充说明");
    // 给模型看的回填块逐题呈现，附加标注紧跟在对应题目后面。
    assert!(tool.content.contains("问：选哪个？"));
    assert!(tool.content.contains("答：B,补充说明"));
    assert!(!tool.is_error);
}

#[tokio::test]
async fn a_rejection_denies_the_call() {
    let mounted = mount().await.unwrap();
    let prepared = mounted
        .start(serde_json::from_str(VALID).unwrap(), "turn-1")
        .await
        .unwrap();
    let invoke = {
        let service = mounted.service.clone();
        tokio::spawn(async move { service.invoke(prepared).await.unwrap() })
    };
    let request_id = pending_request(&mounted.questions).await;
    mounted.questions.tool().reject(&request_id, None).unwrap();

    let result = tokio::time::timeout(Duration::from_secs(3), invoke)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        result.outcome(),
        Ok(ToolOutcome::Denied { code: Some(code), .. }) if code == "user_declined"
    ));
}

#[tokio::test]
async fn a_second_question_in_the_same_turn_is_intercepted() {
    let mounted = mount().await.unwrap();
    let prepared = mounted
        .start(serde_json::from_str(VALID).unwrap(), "turn-1")
        .await
        .unwrap();
    let invoke = {
        let service = mounted.service.clone();
        tokio::spawn(async move { service.invoke(prepared).await.unwrap() })
    };
    let request_id = pending_request(&mounted.questions).await;

    // 同一轮的第二次提问：不进等待，得到带标记的错误结果，调用与结果仍然配对。
    let second = mounted
        .start(serde_json::from_str(VALID).unwrap(), "turn-1")
        .await
        .unwrap();
    let result = mounted.service.invoke(second).await.unwrap();
    let Ok(ToolOutcome::Completed(tool)) = result.outcome() else {
        panic!(
            "an intercepted call must still produce a result, got {:?}",
            result.outcome()
        );
    };
    assert!(
        tool.is_error,
        "an intercepted call is a business error: {tool:?}"
    );
    // 拦截结果带元信息标记：界面据此隐藏，模型据此合并提问。
    let marker = tool.structured.as_ref().unwrap();
    assert_eq!(marker["code"], "interactive_tool_limit");
    assert_eq!(marker["turn_id"], "turn-1");
    assert!(
        marker["message"]
            .as_str()
            .unwrap()
            .contains("one interactive tool call per turn")
    );
    // 挂起表里仍然只有第一个提问。
    assert_eq!(mounted.questions.tool().store().len(), 1);

    mounted.questions.tool().reject(&request_id, None).unwrap();
    tokio::time::timeout(Duration::from_secs(3), invoke)
        .await
        .unwrap()
        .unwrap();
}
