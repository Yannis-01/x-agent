//! 三个 context LLM 服务的 Cordis 装配测试：`context-prompt-optimize` /
//! `context-prompt-suggestion` / `context-recap`。
//!
//! 单测只覆盖业务规则（各自 `tests/unit/codeagent/<组件>/tests.rs`），本入口验证适配器的装配：
//! 真实运行时里 `inject` 的必需/可选依赖解析、`apply` 的服务发布，以及调用方经服务句柄拿到的
//! 行为是否与直连业务实例一致。模型目录用假 `ModelAdapter`（`support::fake_model`），会话视图用
//! 内存版 `SessionService`（`support::FakeSession`）。

#[path = "support/mod.rs"]
mod support;

use std::convert::Infallible;
use std::sync::Arc;

use codeagent_plugin_session_management::ContextServiceSnapshot;
use codeagent_plugin_session_management::plugin::codeagent::context_prompt_optimize::ContextPromptOptimizePlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_prompt_suggestion::ContextPromptSuggestionPlugin;
use codeagent_plugin_session_management::plugin::codeagent::context_recap::ContextRecapPlugin;
use context_management_contracts::context::context_recap::{Language, RecapTrigger};
use context_management_contracts::context::service::{
    ContextPromptOptimizeService, ContextPromptSuggestionService, ContextRecapService,
};
use cordis_plugin_sdk::{
    Context, FiberHandle, InjectSpec, PluginRunContext, PreparedPlugin, Runtime,
    sdk::FunctionPlugin,
};
use core_contracts::ModelRole;
use model_access_contracts::services::LlmRuntime;
use tokio::runtime::Handle;

use self::support::fake_model::{Reply, fake_catalog, fake_model, recorded_calls};
use self::support::{FakeSession, FakeSessionPlugin, assistant_message, user_message};

/// 小模型脚本回复：只含白名单单词，能通过建议的质量过滤。
const SUGGESTION_REPLY: &str = "continue";

/// 回顾脚本回复。
const RECAP_REPLY: &str = "用户在迁移模块，下一步运行测试。";

/// 优化脚本回复。
const OPTIMIZE_REPLY: &str = "请把这个函数改成不抛异常的版本";

/// 一次装配：运行时、挂载的插件代次与会话视图。
struct Mounted {
    runtime: Runtime,
    fibers: Vec<FiberHandle>,
}

impl Mounted {
    /// 装配 `FakeSession`、可选模型目录与三个服务插件。
    async fn start(session: Arc<FakeSession>, catalog: Option<Arc<LlmRuntime>>) -> Self {
        let runtime = Runtime::new(Handle::current());
        let ctx = runtime.context();
        let mut fibers = Vec::new();
        fibers.push(
            ctx.spawn(PreparedPlugin::prepare(FakeSessionPlugin, Arc::clone(&session)).unwrap())
                .await
                .unwrap(),
        );
        if let Some(catalog) = catalog {
            fibers.push(
                ctx.plugin(
                    FunctionPlugin::new(
                        "test.model-catalog",
                        |ctx: PluginRunContext, catalog: Arc<Arc<LlmRuntime>>| async move {
                            ctx.provide((*catalog).clone()).unwrap();
                            Ok::<_, Infallible>(())
                        },
                    )
                    .inject(InjectSpec::none()),
                    catalog,
                )
                .await
                .unwrap(),
            );
        }
        for plugin in [
            ctx.spawn(PreparedPlugin::prepare(ContextPromptOptimizePlugin, ()).unwrap())
                .await
                .unwrap(),
            ctx.spawn(PreparedPlugin::prepare(ContextPromptSuggestionPlugin, ()).unwrap())
                .await
                .unwrap(),
            ctx.spawn(PreparedPlugin::prepare(ContextRecapPlugin, ()).unwrap())
                .await
                .unwrap(),
        ] {
            fibers.push(plugin);
        }
        Self { runtime, fibers }
    }

    fn context(&self) -> Context {
        self.runtime.context()
    }

    async fn dispose(self) {
        for fiber in self.fibers.into_iter().rev() {
            fiber.dispose().await.unwrap();
        }
    }
}

/// 装配一个只有 `small` 模型的目录，返回目录与调用记录。
fn catalog_with(reply: &'static str) -> (Arc<LlmRuntime>, support::fake_model::ModelCallLog) {
    let calls = Arc::default();
    let small = fake_model("small", ModelRole::Small, Reply::Text(reply), &calls);
    (Arc::new(fake_catalog(std::slice::from_ref(&small))), calls)
}

/// 注册会话并写入 `pairs` 组「用户问 / 助手答」。
fn session_with(session: &FakeSession, session_id: &core_contracts::SessionId, pairs: usize) {
    session.register(session_id);
    let mut messages = Vec::new();
    for index in 0..pairs {
        messages.push(user_message(&format!("u{index}"), "继续"));
        messages.push(assistant_message(&format!("a{index}"), "已处理"));
    }
    session.set_messages(messages);
}

#[tokio::test]
async fn optimize_service_rewrites_the_draft_through_the_published_service() {
    let (catalog, calls) = catalog_with(OPTIMIZE_REPLY);
    let session = Arc::new(FakeSession::new());
    let mounted = Mounted::start(Arc::clone(&session), Some(Arc::clone(&catalog))).await;
    let optimize = mounted
        .context()
        .service_snapshot::<ContextPromptOptimizeService>()
        .unwrap();

    let rewritten = optimize
        .api
        .optimize_prompt("把这段草稿改清楚", None, None)
        .await
        .unwrap();

    assert_eq!(rewritten, OPTIMIZE_REPLY);
    // 直连小模型一次，调用主体与单次调用约束由业务实现设定。
    let recorded = recorded_calls(&calls);
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].model, "small");
    assert!(recorded[0].single_shot);
    mounted.dispose().await;
}

#[tokio::test]
async fn suggestion_service_suggests_after_two_turns() {
    let (catalog, calls) = catalog_with(SUGGESTION_REPLY);
    let session = Arc::new(FakeSession::new());
    let mounted = Mounted::start(Arc::clone(&session), Some(Arc::clone(&catalog))).await;
    let suggestion = mounted
        .context()
        .service_snapshot::<ContextPromptSuggestionService>()
        .unwrap();
    let session_id = core_contracts::SessionId::from("session-suggestion");
    session_with(&session, &session_id, 2);

    let generated = suggestion
        .api
        .suggest_next(&session_id, None)
        .await
        .unwrap();

    assert_eq!(generated.text, SUGGESTION_REPLY);
    assert_eq!(generated.prompt_id.as_deref(), Some("user_intent"));
    assert!(generated.generation_request_id.is_some());
    assert_eq!(recorded_calls(&calls).len(), 1);
    mounted.dispose().await;
}

#[tokio::test]
async fn recap_service_generates_a_recap_after_five_turns() {
    let (catalog, calls) = catalog_with(RECAP_REPLY);
    let session = Arc::new(FakeSession::new());
    let mounted = Mounted::start(Arc::clone(&session), Some(Arc::clone(&catalog))).await;
    let recap = mounted
        .context()
        .service_snapshot::<ContextRecapService>()
        .unwrap();
    let session_id = core_contracts::SessionId::from("session-recap");
    session_with(&session, &session_id, 5);

    let text = recap
        .api
        .generate_recap(
            &session_id,
            Some(RecapTrigger::Manual),
            None,
            "op-recap".to_owned(),
            Some(Language("zh".to_owned())),
            None,
        )
        .await
        .unwrap();

    assert_eq!(text, RECAP_REPLY);
    assert_eq!(recorded_calls(&calls).len(), 1);
    mounted.dispose().await;
}

#[tokio::test]
async fn recap_service_refuses_early_conversation_without_calling_the_model() {
    let (catalog, calls) = catalog_with(RECAP_REPLY);
    let session = Arc::new(FakeSession::new());
    let mounted = Mounted::start(Arc::clone(&session), Some(Arc::clone(&catalog))).await;
    let recap = mounted
        .context()
        .service_snapshot::<ContextRecapService>()
        .unwrap();
    let session_id = core_contracts::SessionId::from("session-early");
    session_with(&session, &session_id, 2);

    let error = recap
        .api
        .generate_recap(&session_id, None, None, "op-early".to_owned(), None, None)
        .await
        .unwrap_err();

    assert!(
        matches!(
            error,
            context_management_contracts::context::context_recap::RecapError::NoTurn(_)
        ),
        "轮次不足应返回 NoTurn，实际：{error:?}"
    );
    assert!(recorded_calls(&calls).is_empty());
    mounted.dispose().await;
}
