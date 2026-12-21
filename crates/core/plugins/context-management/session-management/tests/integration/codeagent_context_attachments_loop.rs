//! 端到端：真实 agentloop 的四个附件收集时机，以及收集结果是否进入会话与模型请求。
//!
//! 与逐入口的用例不同，这里挂的是真实插件（session → context → context-attachments →
//! agent-runtime），只把会话、提示词与服务端模型换成测试替身：一次真实 Run 会依次经过
//! 用户输入提交、轮次开始、上下文组装与轮次结束，断言收集结果此时才真正到达模型请求。

use crate::support;

use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use agent_runtime_contracts::execution_and_scheduling::{
    AgentOptions, Prompt, RunAgentRequest, SubmissionOutcome,
};
use agent_runtime_contracts::services::execution_and_scheduling::AgentRuntimeService;
use codeagent_plugin_agent_runtime::AgentRuntimePlugin;
use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::plugin::codeagent::context::{
    ContextPlugin, ContextPluginConfig,
};
use codeagent_plugin_session_management::plugin::codeagent::context_attachments::ContextAttachmentsPlugin;
use context_management_contracts::SessionId;
use context_management_contracts::context::context_attachments::{
    AttachmentCollectPhase, AttachmentSerializeService,
};
use context_management_contracts::context::service::context_attachments::{
    AttachmentCollectEvent, ContextAttachmentsService,
};
use context_management_contracts::session::Message;
use context_management_contracts::session::SessionError;
use context_management_contracts::session::{AttachmentMessage, AttachmentMessageExt};
use cordis_plugin_sdk::sdk::FunctionPlugin;
use cordis_plugin_sdk::{Context, FiberHandle, Listener, ListenerOptions, PluginRunContext};
use model_access_contracts::inference::{AdapterCall, AdapterMessage, MessageContent, Role};
use support::FakeSession;
use support::loop_model::{AdapterCallLog, mount_recording_model};
use support::prompt::{FakePrompt, FakePromptPlugin};

/// 测试用附件的提供方类型：文件类附件。
const FILE_SUBTYPE: &str = "file";

/// 收集器贡献的附件的序列化服务：正文作为一条用户侧文本发给模型。
struct FileSerializer;

impl AttachmentSerializeService for FileSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        attachment
            .content
            .as_str()
            .map(|text| AdapterMessage {
                role: Role::User,
                content: MessageContent::Text(text.to_owned()),
            })
            .ok_or_else(|| {
                SessionError::InvalidInput(format!(
                    "attachment subtype {:?} has no text content",
                    attachment.subtype
                ))
            })
    }
}

/// 收集器在每次收集时看到的时机与来源。
struct Seen {
    /// 按发生顺序记录的时机标签。
    phases: Vec<&'static str>,
    /// 每次收集的请求来源；四条收集点都由主线程发起。
    sources: Vec<String>,
}

fn phase_label(phase: &AttachmentCollectPhase) -> &'static str {
    match phase {
        AttachmentCollectPhase::UserPromptSubmit { .. } => "user_prompt_submit",
        AttachmentCollectPhase::TurnStart { .. } => "turn_start",
        AttachmentCollectPhase::TurnEnd { .. } => "turn_end",
        AttachmentCollectPhase::ContextAssembly { .. } => "context_assembly",
    }
}

fn text_attachment(text: &str) -> AttachmentMessage {
    AttachmentMessage::text(FILE_SUBTYPE, text)
}

/// 收集器是它产出的附件的提供方：像其他提供方一样，为自己的附件登记序列化服务。
fn register_file_serializer(root: &Context) {
    root.service_snapshot::<ContextAttachmentsService>()
        .expect("the attachments plugin publishes its service")
        .api
        .register_attachment_serialize_service(FILE_SUBTYPE, Box::new(FileSerializer))
        .expect("a fresh attachments service accepts the registration");
}

/// 挂一个记录型收集器：每个时机各贡献一条以时机命名的附件。
async fn mount_collector(root: &Context, seen: Arc<Mutex<Seen>>) -> FiberHandle {
    let listener = Listener::<AttachmentCollectEvent>::mapper(move |_, mut payload| {
        let seen = Arc::clone(&seen);
        async move {
            let label = phase_label(&payload.phase);
            {
                let mut seen = seen.lock().unwrap();
                seen.phases.push(label);
                seen.sources.push(payload.query_source.0.clone());
            }
            payload
                .attachments
                .push(text_attachment(&format!("attachment:{label}")));
            Ok::<_, cordis_plugin_sdk::CallbackError>(payload)
        }
    });
    root.plugin(
        FunctionPlugin::new(
            "test.attachment-collector",
            move |run: PluginRunContext, _: Arc<()>| {
                run.on(listener.clone().options(ListenerOptions::global()))
                    .unwrap();
                async { Ok::<_, Infallible>(()) }
            },
        ),
        (),
    )
    .await
    .unwrap()
}

/// 模型请求里出现的用户侧文本，按消息顺序；附件以用户侧文本消息进入请求。
fn request_user_texts(call: &AdapterCall) -> Vec<String> {
    call.messages
        .iter()
        .filter_map(|message| match (&message.role, &message.content) {
            (Role::User, MessageContent::Text(text)) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// 会话里已落盘的附件文本，按消息顺序。
fn session_attachment_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::Attachment(body) => body.content.as_str().map(ToString::to_string),
            _ => None,
        })
        .collect()
}

/// 只留收集器自己产出的附件：自留项（如 `date_change`）也走同一条写链，单独断言。
fn collected(texts: Vec<String>) -> Vec<String> {
    texts
        .into_iter()
        .filter(|text| text.starts_with("attachment:"))
        .collect()
}

#[tokio::test]
async fn a_real_run_collects_every_hook_point_and_injects_them_into_the_request() {
    let (runtime, root) = support::runtime();
    let fake = Arc::new(FakeSession::new());
    let session = SessionId::from("attachment-e2e");
    fake.register(&session);

    // 附件服务先于 context 就绪：context 只在激活时装配可选依赖。
    root.plugin(support::FakeSessionPlugin, fake.clone())
        .await
        .unwrap();
    root.plugin(FakePromptPlugin, FakePrompt::new("SYS"))
        .await
        .unwrap();
    root.plugin(ContextAttachmentsPlugin, ()).await.unwrap();
    root.plugin(ContextPlugin, ContextPluginConfig::default())
        .await
        .unwrap();
    let calls: AdapterCallLog = Arc::new(Mutex::new(Vec::new()));
    mount_recording_model(&root, &calls).await;
    root.plugin(codeagent_plugin_session_state::SessionStatePlugin, ())
        .await
        .unwrap();
    root.plugin(AgentRuntimePlugin, None).await.unwrap();

    let seen = Arc::new(Mutex::new(Seen {
        phases: Vec::new(),
        sources: Vec::new(),
    }));
    let _collector = mount_collector(&root, Arc::clone(&seen)).await;
    register_file_serializer(&root);

    let runtime_service = root.service_snapshot::<AgentRuntimeService>().unwrap();
    let receipt = runtime_service
        .api
        .run_agent(RunAgentRequest::new(
            session.clone(),
            Prompt::text("hello"),
            AgentOptions::new("a".into(), "assistant"),
        ))
        .await
        .unwrap();
    let report = runtime_service
        .api
        .wait_submission(&session, &receipt.submission_id)
        .await
        .unwrap();
    let SubmissionOutcome::Executed(run) = report.outcome else {
        panic!("一次受理的输入必须执行到终态");
    };
    assert_eq!(run.reply.as_deref(), Some("ok"));

    // 一：四个收集时机在一次 Run 里都触发，且来源是主线程。
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.phases,
        vec![
            "user_prompt_submit",
            "turn_start",
            "context_assembly",
            "turn_end"
        ],
        "收集时机必须按生命周期顺序各触发一次"
    );
    assert_eq!(
        seen.sources,
        vec!["main".to_string(); 4],
        "四条收集点都由主线程发起"
    );
    drop(seen);

    // 二：模型请求里既有写入会话的用户输入提交与轮次开始附件，也有组装期收集的附件；组装期
    // 收集到的附件同样写入会话，排在会话消息的末尾。
    let calls = calls.lock().unwrap();
    let call = calls.first().expect("一次 Run 至少发出一次模型请求");
    assert_eq!(
        collected(request_user_texts(call)),
        vec![
            "attachment:user_prompt_submit",
            "attachment:turn_start",
            "attachment:context_assembly",
        ],
        "请求顺序：会话里的用户输入提交与轮次开始附件 → 写在会话末尾的组装期附件"
    );
    // 自留项只在主线程发布：本次 Run 的来源是 main，日期提醒恰好出现一次（面向模型时被
    // system-reminder 包裹，按正文特征识别）。
    assert_eq!(
        request_user_texts(call)
            .iter()
            .filter(|text| text.contains("Today's date is"))
            .count(),
        1,
        "自留的 date_change 只对主线程发布一次"
    );

    // 三：四个收集时机收集到的附件都写入会话，顺序与收集时机的先后一致。
    let texts = collected(session_attachment_texts(&fake.messages_snapshot()));
    assert_eq!(
        texts,
        vec![
            "attachment:user_prompt_submit",
            "attachment:turn_start",
            "attachment:context_assembly",
            "attachment:turn_end",
        ],
        "组装期收集到的附件同样写入会话"
    );
    drop(runtime);
}
