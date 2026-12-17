//! 用量端口读工具清单的异步路径：清单经 `await` 读取，不在异步运行时里同步等待。

use super::*;
use core_contracts::AgentIdentity;
use model_access_contracts::inference::ToolSchema;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tool_execution_contracts::{ToolCatalogApi, ToolCatalogError};

/// 慢速工具目录：`list_tools` 先让出执行权一段时间再返回清单，并记录每次查询的会话与模型。
struct SlowCatalog {
    delay: Duration,
    tools: Vec<ToolSchema>,
    received: Mutex<Vec<(SessionId, ModelRef)>>,
}

impl SlowCatalog {
    fn new(delay: Duration, tools: Vec<ToolSchema>) -> Self {
        Self {
            delay,
            tools,
            received: Mutex::new(Vec::new()),
        }
    }
}

impl ToolCatalogApi for SlowCatalog {
    fn list_tools<'a>(
        &'a self,
        session_id: &'a SessionId,
        _agent: Option<&AgentIdentity>,
        model: &'a ModelRef,
    ) -> context_management_contracts::BoxFuture<'a, Result<Vec<ToolSchema>, ToolCatalogError>>
    {
        self.received
            .lock()
            .unwrap()
            .push((session_id.clone(), model.clone()));
        let delay = self.delay;
        let tools = self.tools.clone();
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Ok(tools)
        })
    }
}

/// 失败的工具目录：读取直接返回错误。
struct FailingCatalog;

impl ToolCatalogApi for FailingCatalog {
    fn list_tools<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _agent: Option<&'a AgentIdentity>,
        _model: &'a ModelRef,
    ) -> context_management_contracts::BoxFuture<'a, Result<Vec<ToolSchema>, ToolCatalogError>>
    {
        Box::pin(async move { Err(ToolCatalogError::Unavailable("offline".to_owned())) })
    }
}

fn tool(name: &str) -> ToolSchema {
    ToolSchema {
        name: name.to_owned(),
        description: Some(String::new()),
        input_schema: serde_json::json!({}),
        cache_control: None,
        allowed_callers: None,
        defer_loading: None,
        eager_input_streaming: None,
        strict: None,
    }
}

fn session() -> SessionId {
    SessionId::from("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0".to_owned())
}

fn model() -> ModelRef {
    ModelRef {
        provider_id: Some("mock".to_owned()),
        model_id: "mock-model".to_owned(),
    }
}

/// SDV for the tool list read.
/// # Brief
/// The catalog read is awaited: on a single-threaded runtime the concurrently spawned ticker keeps
/// making progress while the catalog is pending, which a blocking wait on the future would prevent.
/// The session and model of the request are passed through unchanged.
#[tokio::test(flavor = "current_thread")]
async fn the_tool_list_awaits_the_catalog_instead_of_blocking_the_runtime() {
    let catalog = ToolCatalogService {
        api: Box::new(SlowCatalog::new(
            Duration::from_millis(60_u64),
            vec![tool("Read"), tool("Write")],
        )),
    };
    let ticks = Arc::new(AtomicUsize::new(0));
    let ticker = tokio::spawn({
        let ticks = Arc::clone(&ticks);
        async move {
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(10_u64)).await;
                ticks.fetch_add(1, Ordering::SeqCst);
            }
        }
    });

    let listed = tool_list(Some(&catalog), &session(), &model()).await;

    assert_eq!(
        listed
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["Read", "Write"],
        "清单原样返回"
    );
    assert_eq!(
        ticks.load(Ordering::SeqCst),
        3_usize,
        "清单等待期间运行时应能推进其他任务：同步等待会把单线程运行时卡住"
    );
    ticker.await.unwrap();
}

/// SDV for a missing or failing catalog.
/// # Brief
/// Without a catalog, or when the read fails, the assembly falls back to an empty list instead of
/// failing the whole brief; the request is not sent anywhere.
#[tokio::test]
async fn without_a_catalog_or_on_error_the_tool_list_is_empty() {
    assert!(tool_list(None, &session(), &model()).await.is_empty());

    let failing = ToolCatalogService {
        api: Box::new(FailingCatalog),
    };
    assert!(
        tool_list(Some(&failing), &session(), &model())
            .await
            .is_empty(),
        "读取失败按空清单估算"
    );
}
