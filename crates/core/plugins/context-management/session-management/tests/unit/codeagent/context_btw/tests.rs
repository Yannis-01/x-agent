//! `context-btw` 的规则单元测试：单轮无工具请求形状（AR-BTW-04/05）、前缀复用（AR-BTW-01）、
//! 进行中消息剥离（AR-BTW-02）、双锚定指令（AR-BTW-03），以及终态判别与用量映射。
//!
//! 装配用真实的 `ContextBtwPlugin`，模型用 `support::btw_model` 的可配置假件：请求载荷与生成
//! 控制项都从录制内容断言，判定结果从契约返回类型断言。

use std::sync::Arc;

use context_management_contracts::QuerySource;
use context_management_contracts::SessionId;
use context_management_contracts::context::RequestContext;
use context_management_contracts::context::context_btw::{BtwError, BtwReply};
use context_management_contracts::context::service::ContextBtwService;
use context_management_contracts::session::MessageRevision;
use cordis_plugin_sdk::{FiberHandle, PreparedPlugin, Runtime};
use core_contracts::{ErrorCategory, ModelRef, ModelUsage};
use model_access_contracts::inference::{
    AdapterMessage, CacheControl, CacheTtl, CallPurpose, ContentBlock, MessageContent, Role,
    SystemBlock, ToolSchema,
};
use serde_json::json;
use tokio::runtime::Handle;

use crate::ContextServiceSnapshot;
use crate::codeagent::context_btw::{
    REPLY_TOOL_ATTEMPT, SIDE_QUESTION_PREAMBLE, USAGE_HINT, anchored_question, extract_reply,
    prepare_question, strip_in_progress_assistant,
};
use crate::plugin::codeagent::context_btw::ContextBtwPlugin;
use crate::support::btw_model::{BtwModel, BtwRecorder, BtwScript, mount_btw_model};

/// 合法会话 ID：与端点同一口径（UUID 形状）。
const SESSION_ID: &str = "11111111-1111-4111-8111-111111111111";

fn sid() -> SessionId {
    SessionId::from(SESSION_ID)
}

/// 一篇带缓存标记的系统提示段。
fn system_block(text: &str, cached: bool) -> SystemBlock {
    SystemBlock {
        text: text.to_owned(),
        cache_control: cached.then_some(CacheControl {
            ttl: CacheTtl::FiveMinutes,
        }),
    }
}

/// 一条纯文本消息。
fn text_message(role: Role, text: &str) -> AdapterMessage {
    AdapterMessage {
        role,
        content: MessageContent::Text(text.to_owned()),
    }
}

/// 一条只有思考块、没有正文的 assistant 消息（进行中的形态）。
fn thinking_message() -> AdapterMessage {
    AdapterMessage {
        role: Role::Assistant,
        content: MessageContent::Blocks(vec![ContentBlock::Thinking {
            thinking: "还在想".to_owned(),
            signature: None,
        }]),
    }
}

fn tool_use_message(id: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.to_owned(),
        name: "Read".to_owned(),
        input: json!({}),
        caller: None,
        cache_control: None,
    }
}

fn tool_result_message(id: &str) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: id.to_owned(),
        content: Some(MessageContent::Text("ok".to_owned())),
        is_error: Some(false),
        cache_control: None,
    }
}

fn tool_schema(name: &str) -> ToolSchema {
    ToolSchema {
        name: name.to_owned(),
        description: Some("读文件".to_owned()),
        input_schema: json!({"type": "object"}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    }
}

/// 一份与主循环同形的请求快照：两段系统提示、三条消息、一个工具。
fn request_context() -> RequestContext {
    RequestContext {
        session_id: sid(),
        revision: MessageRevision {
            revision_id: "rev-1".to_owned(),
        },
        model: ModelRef {
            provider_id: Some("test".to_owned()),
            model_id: "test-model".to_owned(),
        },
        query_source: QuerySource("main".to_owned()),
        system: vec![
            system_block("系统提示一", true),
            system_block("系统提示二", false),
        ],
        messages: vec![
            text_message(Role::User, "主对话的问题"),
            text_message(Role::Assistant, "主对话的回答"),
        ],
        tools: vec![tool_schema("Read")],
    }
}

/// 已挂载的运行时：插件发布出 `ContextBtwService`，模型按脚本应答。
struct Mounted {
    /// 运行时要活到测试结束：上下文随它一起退役。
    runtime: Runtime,
    fibers: Vec<FiberHandle>,
    recorder: BtwRecorder,
}

impl Mounted {
    /// 挂载真实插件与假模型。
    async fn start(script: BtwScript) -> Self {
        let recorder = BtwRecorder::default();
        let runtime = Runtime::new(Handle::current());
        let ctx = runtime.context();
        mount_btw_model(&ctx, BtwModel::new(script, &recorder)).await;
        let fibers = vec![
            ctx.spawn(PreparedPlugin::prepare(ContextBtwPlugin, ()).unwrap())
                .await
                .unwrap(),
        ];
        Self {
            runtime,
            fibers,
            recorder,
        }
    }

    /// 不挂载模型服务的装配：验证「运行时未就绪」的降级。
    async fn without_model() -> Self {
        let runtime = Runtime::new(Handle::current());
        let ctx = runtime.context();
        let fibers = vec![
            ctx.spawn(PreparedPlugin::prepare(ContextBtwPlugin, ()).unwrap())
                .await
                .unwrap(),
        ];
        Self {
            runtime,
            fibers,
            recorder: BtwRecorder::default(),
        }
    }

    fn service(&self) -> Arc<ContextBtwService> {
        self.runtime
            .context()
            .service_snapshot::<ContextBtwService>()
            .expect("context-btw 服务必须发布")
    }

    /// 按契约方法提问（调用方给快照）。
    async fn ask_with(
        &self,
        question: &str,
        request: &RequestContext,
    ) -> Result<BtwReply, BtwError> {
        self.service()
            .api
            .run_side_question(&sid(), question, request)
            .await
    }

    /// 按契约方法提问（默认快照）。
    async fn ask(&self, question: &str) -> Result<BtwReply, BtwError> {
        self.ask_with(question, &request_context()).await
    }

    async fn dispose(self) {
        for fiber in self.fibers.into_iter().rev() {
            fiber.dispose().await.unwrap();
        }
    }
}

/// 假模型收到的唯一一次请求。
fn only_call(recorder: &BtwRecorder) -> model_access_contracts::inference::AdapterCall {
    let calls = recorder.calls();
    assert_eq!(calls.len(), 1, "旁路只允许一次模型分发");
    calls.into_iter().next().expect("已断言一条记录")
}

// ─── 单轮、无工具、不共享缓存（AR-BTW-04/05） ────────────────────────────────

#[tokio::test]
async fn side_question_is_single_turn_without_tools() {
    let mounted = Mounted::start(BtwScript::text("42")).await;

    let reply = mounted.ask("这个数是多少").await.unwrap();

    assert_eq!(reply.response, "42");
    let call = only_call(&mounted.recorder);
    assert!(call.tools.is_empty(), "旁路必须 deny-all 工具");
    assert_eq!(call.purpose, CallPurpose::Auxiliary);
    let budget = call.budget.expect("旁路必须带预算");
    assert_eq!(budget.max_attempts.get(), 1_u32);
    mounted.dispose().await;
}

#[tokio::test]
async fn side_question_skips_cache_write_and_requests_cache_read() {
    let mounted = Mounted::start(BtwScript::text("42")).await;

    mounted.ask("这个数是多少").await.unwrap();

    let controls = mounted.recorder.controls();
    let controls = controls[0].as_ref().expect("必须带生成控制项");
    assert_eq!(controls.skip_cache_write, Some(true), "不得产出共享后缀");
    assert_eq!(
        controls.enable_prompt_caching,
        Some(true),
        "必须请求提示缓存"
    );
    assert_eq!(controls.thinking, None, "不覆盖主线程的思考配置");
    mounted.dispose().await;
}

// ─── 前缀复用（AR-BTW-01） ────────────────────────────────────────────────────

#[tokio::test]
async fn side_question_reuses_the_request_prefix() {
    let mounted = Mounted::start(BtwScript::text("42")).await;
    let request = request_context();

    mounted.ask_with("这个数是多少", &request).await.unwrap();

    let call = only_call(&mounted.recorder);
    assert_eq!(call.system.len(), 2, "系统提示段必须逐段复用");
    assert_eq!(call.system[0].text, "系统提示一");
    assert!(
        call.system[0].cache_control.is_some(),
        "缓存标记必须原样保留，否则前缀缓存命中不了"
    );
    assert_eq!(call.system[1].text, "系统提示二");
    assert_eq!(call.messages.len(), 3, "两条前缀消息 + 一条旁路提问");
    assert_eq!(call.messages[0].role, Role::User);
    assert_eq!(call.messages[1].role, Role::Assistant);
    mounted.dispose().await;
}

#[tokio::test]
async fn side_question_wraps_the_question_with_both_anchors() {
    let mounted = Mounted::start(BtwScript::text("42")).await;

    mounted.ask("  这个数是多少  ").await.unwrap();

    let call = only_call(&mounted.recorder);
    let last = call.messages.last().expect("末条是旁路提问");
    let MessageContent::Text(text) = &last.content else {
        panic!("旁路提问必须是纯文本消息");
    };
    assert!(text.starts_with(SIDE_QUESTION_PREAMBLE));
    assert!(
        text.trim_end().ends_with("这个数是多少"),
        "问题本体必须去空白后挂在锚定之后"
    );
    assert!(
        text.trim_end()
            .ends_with("</system-reminder>\n这个数是多少")
    );
    mounted.dispose().await;
}

// ─── 进行中消息剥离（AR-BTW-02） ──────────────────────────────────────────────

#[tokio::test]
async fn side_question_strips_the_in_progress_assistant_message() {
    let mounted = Mounted::start(BtwScript::text("42")).await;
    let mut request = request_context();
    request.messages.push(thinking_message());

    mounted.ask_with("这个数是多少", &request).await.unwrap();

    let call = only_call(&mounted.recorder);
    assert_eq!(call.messages.len(), 3, "进行中的 assistant 消息必须被剥离");
    assert_eq!(call.messages[1].role, Role::Assistant);
    mounted.dispose().await;
}

#[test]
fn stripping_keeps_blank_assistant_messages_in_the_middle() {
    let messages = vec![
        text_message(Role::User, "问题"),
        thinking_message(),
        text_message(Role::Assistant, "回答"),
        thinking_message(),
    ];

    let stripped = strip_in_progress_assistant(&messages);

    assert_eq!(stripped.len(), 3, "只剥末尾连续的进行中消息");
    assert!(matches!(&stripped[1].content, MessageContent::Blocks(_)));
}

/// 末尾工具调用没有结果（在途或未回填）：连同其后已写入的部分结果一起截断。
#[test]
fn stripping_removes_an_unanswered_tool_call_and_partial_results() {
    let messages = vec![
        text_message(Role::User, "问题"),
        AdapterMessage {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![
                tool_use_message("call-a"),
                tool_use_message("call-b"),
            ]),
        },
        AdapterMessage {
            role: Role::User,
            content: MessageContent::Blocks(vec![tool_result_message("call-a")]),
        },
    ];

    let stripped = strip_in_progress_assistant(&messages);

    assert_eq!(stripped.len(), 1, "未完成的工具交换必须整体截断");
    assert_eq!(stripped[0].role, Role::User);
}

/// 已配对的工具交换保持原样。
#[test]
fn stripping_keeps_a_fully_paired_tool_exchange() {
    let messages = vec![
        text_message(Role::User, "问题"),
        AdapterMessage {
            role: Role::Assistant,
            content: MessageContent::Blocks(vec![tool_use_message("call-a")]),
        },
        AdapterMessage {
            role: Role::User,
            content: MessageContent::Blocks(vec![tool_result_message("call-a")]),
        },
    ];

    assert_eq!(strip_in_progress_assistant(&messages).len(), 3);
}

// ─── 终态判别 ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn tool_attempt_returns_rephrasing_guidance() {
    let mounted = Mounted::start(BtwScript::tool_call("Read")).await;

    let reply = mounted.ask("帮我读个文件").await.unwrap();

    assert!(reply.response.contains("The model tried to call Read"));
    assert!(reply.response.contains("Try rephrasing"));
    mounted.dispose().await;
}

#[tokio::test]
async fn thinking_only_reply_is_no_response() {
    let mounted = Mounted::start(BtwScript::thinking_only()).await;

    let error = mounted.ask("这个数是多少").await.unwrap_err();

    assert!(matches!(error, BtwError::NoResponse));
    mounted.dispose().await;
}

#[tokio::test]
async fn dispatch_failure_maps_to_api_error() {
    let mounted = Mounted::start(BtwScript::Failure(ErrorCategory::Unavailable)).await;

    let error = mounted.ask("这个数是多少").await.unwrap_err();

    let BtwError::Api(text) = error else {
        panic!("分发失败必须映射成 Api");
    };
    assert!(text.starts_with("(API error: "), "错误文案要可透出");
    mounted.dispose().await;
}

#[tokio::test]
async fn empty_question_never_calls_the_model() {
    let mounted = Mounted::start(BtwScript::text("42")).await;

    let error = mounted.ask("   ").await.unwrap_err();

    assert!(matches!(error, BtwError::NoResponse));
    assert!(
        mounted.recorder.calls().is_empty(),
        "空问题不得消耗模型调用"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn absent_model_runtime_is_no_response() {
    let mounted = Mounted::without_model().await;

    let error = mounted.ask("这个数是多少").await.unwrap_err();

    assert!(matches!(error, BtwError::NoResponse));
    mounted.dispose().await;
}

// ─── 用量映射 ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn usage_is_normalized() {
    let usage = ModelUsage {
        input_tokens: 11,
        output_tokens: 7,
        cached_input_tokens: 5,
        cost_micros: 0,
    };
    let mounted = Mounted::start(BtwScript::text_with_usage("42", usage)).await;

    let reply = mounted.ask("这个数是多少").await.unwrap();

    assert_eq!(reply.usage.input_tokens, 11);
    assert_eq!(reply.usage.output_tokens, 7);
    assert_eq!(reply.usage.cache_read_input_tokens, 5);
    assert_eq!(reply.usage.cache_creation_input_tokens, 0);
    mounted.dispose().await;
}

// ─── 纯函数口径 ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn repeated_question_is_served_from_the_session_cache() {
    let mounted = Mounted::start(BtwScript::text("42")).await;

    let first = mounted.ask("这个数是多少").await.unwrap();
    // 首尾空白不影响命中：缓存键是去空白后的问题。
    let second = mounted.ask("  这个数是多少  ").await.unwrap();

    assert_eq!(first.response, "42");
    assert_eq!(second.response, first.response);
    assert_eq!(
        mounted.recorder.calls().len(),
        1_usize,
        "命中缓存不得再发模型请求"
    );
    mounted.dispose().await;
}

#[tokio::test]
async fn a_new_question_clears_the_cached_answer() {
    let mounted = Mounted::start(BtwScript::text("42")).await;

    mounted.ask("问题一").await.unwrap();
    mounted.ask("问题一").await.unwrap();
    mounted.ask("问题二").await.unwrap();
    mounted.ask("问题二").await.unwrap();

    assert_eq!(
        mounted.recorder.calls().len(),
        2_usize,
        "换问题后重新分发，同一问题再命中"
    );
    mounted.dispose().await;
}

#[test]
fn anchored_question_puts_the_question_after_the_reminder() {
    let anchored = anchored_question("  问题  ");

    assert_eq!(anchored, format!("{SIDE_QUESTION_PREAMBLE}\n问题"));
}

#[test]
fn prepare_question_rejects_blank_input() {
    assert_eq!(prepare_question("  \n "), None);
    assert_eq!(prepare_question(" 问题 "), Some("问题"));
    assert!(USAGE_HINT.contains("/also"));
}

#[test]
fn extract_reply_flattens_text_blocks_around_thinking() {
    let blocks = vec![
        ContentBlock::Thinking {
            thinking: "想".to_owned(),
            signature: None,
        },
        ContentBlock::Text {
            text: "第一段".to_owned(),
            citations: None,
            cache_control: None,
        },
        ContentBlock::Text {
            text: "第二段".to_owned(),
            citations: None,
            cache_control: None,
        },
    ];

    assert_eq!(
        extract_reply(&blocks),
        crate::codeagent::context_btw::ReplyExtract::Text("第一段第二段".to_owned())
    );
}

#[test]
fn tool_attempt_hint_carries_the_tool_name() {
    let hint = crate::codeagent::context_btw::REPLY_TOOL_ATTEMPT;
    assert!(hint.contains("<name>"), "占位符必须保留");
    assert!(!REPLY_TOOL_ATTEMPT.contains("{"));

    let rendered = hint.replace("<name>", "Bash");
    assert!(rendered.contains("Bash"));
}
