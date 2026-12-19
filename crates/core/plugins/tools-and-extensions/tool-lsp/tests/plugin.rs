//! Cordis adapter acceptance for the LSP registration and its gate.
#[path = "support/fixture.rs"]
#[allow(dead_code)]
mod fixture;

use codeagent_plugin_tool_lsp::{
    CallEdge, CallHierarchyItem, Hover, LSP_TOOL_NAME, LanguageFuture, LanguageService,
    LanguageServiceHandle, LspConfig, LspOptions, LspPlugin, LspPosition, LspResult, NoGitignore,
    Symbol, SymbolLocation,
};
use fixture::*;
use language_service_contracts::LanguageServiceSlot;
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tool_execution_contracts::*;

/// A language service with fixed answers and a counter for each operation.
#[derive(Default)]
struct StubLanguage {
    connected: Mutex<bool>,
    /// Arguments of every file-scoped call, in call order.
    paths: Mutex<Vec<PathBuf>>,
    definitions: Mutex<Vec<SymbolLocation>>,
    symbols: Mutex<Vec<Symbol>>,
    items: Mutex<Vec<CallHierarchyItem>>,
    edges: Mutex<Vec<CallEdge>>,
    calls: AtomicUsize,
}

impl LanguageService for StubLanguage {
    fn is_connected<'a>(&'a self, _path: &'a Path) -> LanguageFuture<'a, bool> {
        Box::pin(std::future::ready(*self.connected.lock().unwrap()))
    }
    fn definition<'a>(
        &'a self,
        path: &'a Path,
        _position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.paths.lock().unwrap().push(path.to_path_buf());
        Box::pin(std::future::ready(Some(Ok(self
            .definitions
            .lock()
            .unwrap()
            .clone()))))
    }
    fn references<'a>(
        &'a self,
        _path: &'a Path,
        _position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>> {
        Box::pin(std::future::ready(Some(Ok(self
            .definitions
            .lock()
            .unwrap()
            .clone()))))
    }
    fn hover<'a>(
        &'a self,
        _path: &'a Path,
        _position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Hover>> {
        Box::pin(std::future::ready(Some(Ok(Hover {
            contents: "fn stub() -> u32".into(),
        }))))
    }
    fn document_symbols<'a>(
        &'a self,
        _path: &'a Path,
    ) -> LanguageFuture<'a, LspResult<Vec<Symbol>>> {
        Box::pin(std::future::ready(Some(Ok(self
            .symbols
            .lock()
            .unwrap()
            .clone()))))
    }
    fn workspace_symbols<'a>(
        &'a self,
        _directory: &'a Path,
        _query: &'a str,
    ) -> LanguageFuture<'a, LspResult<Vec<Symbol>>> {
        Box::pin(std::future::ready(Some(Ok(self
            .symbols
            .lock()
            .unwrap()
            .clone()))))
    }
    fn implementation<'a>(
        &'a self,
        _path: &'a Path,
        _position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>> {
        Box::pin(std::future::ready(Some(Ok(self
            .definitions
            .lock()
            .unwrap()
            .clone()))))
    }
    fn call_hierarchy_prepare<'a>(
        &'a self,
        _path: &'a Path,
        _position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<CallHierarchyItem>>> {
        Box::pin(std::future::ready(Some(Ok(self
            .items
            .lock()
            .unwrap()
            .clone()))))
    }
    fn incoming_calls<'a>(
        &'a self,
        _item: &'a CallHierarchyItem,
    ) -> LanguageFuture<'a, LspResult<Vec<CallEdge>>> {
        Box::pin(std::future::ready(Some(Ok(self
            .edges
            .lock()
            .unwrap()
            .clone()))))
    }
    fn outgoing_calls<'a>(
        &'a self,
        _item: &'a CallHierarchyItem,
    ) -> LanguageFuture<'a, LspResult<Vec<CallEdge>>> {
        Box::pin(std::future::ready(Some(Ok(self
            .edges
            .lock()
            .unwrap()
            .clone()))))
    }
    fn did_change<'a>(&'a self, _path: &'a Path) -> LanguageFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }
}

fn location(path: &str, line: u32) -> SymbolLocation {
    SymbolLocation {
        path: PathBuf::from(path),
        position: Some(LspPosition { line, character: 2 }),
    }
}

fn item(name: &str) -> CallHierarchyItem {
    CallHierarchyItem {
        name: name.into(),
        kind: "function".into(),
        location: location("/work/lib.rs", 3),
        range: [2, 0, 3, 1],
        selection_range: [2, 4, 2, 10],
    }
}

/// 把一个语言服务发布成宿主的服务槽。再次调用等于宿主重新挂载：新的服务取代
/// 旧的，按句柄解析的调用方会看到它，持有旧对象的调用方不会。
async fn publish(
    context: &cordis_plugin_sdk::Context,
    language: Arc<StubLanguage>,
) -> cordis_plugin_sdk::FiberHandle {
    let owner = context
        .plugin(
            SlotHost {
                slot: Arc::new(LanguageServiceSlot(language)),
            },
            (),
        )
        .await
        .unwrap();
    owner.ready().await.unwrap();
    owner
}

/// 测试用插件：挂载后发布给定的语言服务槽。
struct SlotHost {
    slot: Arc<LanguageServiceSlot>,
}

impl cordis_plugin_sdk::Plugin for SlotHost {
    type Config = ();
    type Input = ();
    type PrepareError = std::convert::Infallible;
    type ApplyError = std::io::Error;

    fn name(&self) -> &str {
        "test.tool-lsp.slot-host"
    }

    fn prepare(&self, (): ()) -> Result<(), std::convert::Infallible> {
        Ok(())
    }

    async fn apply(
        &self,
        context: cordis_plugin_sdk::PluginRunContext,
        (): &(),
    ) -> Result<(), std::io::Error> {
        context
            .provide(Arc::clone(&self.slot))
            .map(|_| ())
            .map_err(std::io::Error::other)
    }
}
async fn mount(
    f: &Fixture,
    language: Arc<StubLanguage>,
    enabled: bool,
) -> cordis_plugin_sdk::FiberHandle {
    let publisher = publish(&f.context, language).await;
    let owner = f
        .context
        .plugin(
            LspPlugin,
            LspConfig {
                scope: f.authority.root_scope(),
                registration: f.registration(),
                options: LspOptions::new(f.main.clone()),
                language: LanguageServiceHandle::new(f.context.clone()),
                ignore: Arc::new(NoGitignore),
                enabled,
            },
        )
        .await
        .unwrap();
    // 发布方与工具同寿命：用例释放工具时一并释放它。
    let _ = publisher;
    owner
}

/// 宿主重新挂载后，工具必须连到新的服务。装配时把服务对象保存进配置的写法
/// 会一直停在旧的那一版上，这里固定住按调用解析的行为。
#[tokio::test]
async fn the_tool_follows_a_republished_language_service() {
    let f = Fixture::new().await;
    let first = Arc::new(StubLanguage::default());
    let publisher = publish(&f.context, Arc::clone(&first)).await;
    let owner = f
        .context
        .plugin(
            LspPlugin,
            LspConfig {
                scope: f.authority.root_scope(),
                registration: f.registration(),
                options: LspOptions::new(f.main.clone()),
                language: LanguageServiceHandle::new(f.context.clone()),
                ignore: Arc::new(NoGitignore),
                enabled: true,
            },
        )
        .await
        .unwrap();
    let invocation = f
        .invoke(call(
            LSP_TOOL_NAME,
            json!({"operation":"hover","filePath": f.main.join("lib.rs"), "line":1, "character":1}),
        ))
        .await;
    assert!(
        result(&invocation)
            .content
            .contains("No language server is connected"),
        "the first host has no server: {:?}",
        result(&invocation).structured
    );
    // 宿主重新挂载：旧实例退役，新的、已连接的服务发布。
    publisher.dispose().await.unwrap();
    let second = Arc::new(StubLanguage::default());
    *second.connected.lock().unwrap() = true;
    publish(&f.context, Arc::clone(&second)).await;
    let invocation = f
        .invoke(call(
            LSP_TOOL_NAME,
            json!({"operation":"hover","filePath": f.main.join("lib.rs"), "line":1, "character":1}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{:?}", out.structured);
    // 内容来自第二个桩：只有它报告已连接，第一个桩始终返回未连接。
    assert_eq!(out.content, "hover: fn stub() -> u32");
    assert_eq!(first.calls.load(Ordering::SeqCst), 0);
    owner.dispose().await.unwrap();
    f.close().await;
}
#[tokio::test]
async fn lsp_factory_reports_its_logical_plugin_identity() {
    let factory = codeagent_plugin_tool_lsp::Factory;
    assert_eq!(factory.descriptor().plugin_id, "tool_lsp");
    assert_eq!(codeagent_plugin_tool_lsp::PLUGIN_ID, "tool_lsp");
}

#[tokio::test]
async fn the_disabled_gate_registers_nothing() {
    let f = Fixture::new().await;
    let language = Arc::new(StubLanguage::default());
    *language.connected.lock().unwrap() = true;
    let owner = mount(&f, language, false).await;

    let lookup = f
        .service
        .lookup(&ToolName::new(LSP_TOOL_NAME).unwrap(), &f.policy())
        .unwrap();
    assert!(
        lookup.is_none(),
        "a disabled LSP gate must not register the tool"
    );
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn an_unconnected_language_service_returns_guidance_not_an_error() {
    let f = Fixture::new().await;
    let language = Arc::new(StubLanguage::default());
    *language.connected.lock().unwrap() = false;
    let owner = mount(&f, language, true).await;

    let invocation = f
        .invoke(call(
            LSP_TOOL_NAME,
            json!({"operation":"hover","filePath": f.main.join("lib.rs"), "line":1, "character":1}),
        ))
        .await;
    let out = result(&invocation);
    assert!(!out.is_error, "{:?}", out.structured);
    assert!(
        out.content.contains("No language server is connected"),
        "{}",
        out.content
    );
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn hover_and_definition_are_shaped_from_the_service() {
    let f = Fixture::new().await;
    let language = Arc::new(StubLanguage::default());
    *language.connected.lock().unwrap() = true;
    language
        .definitions
        .lock()
        .unwrap()
        .push(location(&f.main.join("lib.rs").to_string_lossy(), 9));
    let owner = mount(&f, language, true).await;

    let invocation = f
        .invoke(call(
            LSP_TOOL_NAME,
            json!({"operation":"hover","filePath": f.main.join("lib.rs"), "line":4, "character":2}),
        ))
        .await;
    let out = result(&invocation);
    assert_eq!(out.content, "hover: fn stub() -> u32");

    let invocation = f
        .invoke(call(
            LSP_TOOL_NAME,
            json!({"operation":"goToDefinition","filePath": f.main.join("lib.rs"), "line":4, "character":2}),
        ))
        .await;
    let out = result(&invocation);
    let structured = out.structured.as_ref().unwrap();
    assert_eq!(structured["result_count"], 1);
    // Positions are reported 1-based to the model.
    assert_eq!(structured["symbols"][0]["line"], 10);
    assert_eq!(structured["symbols"][0]["character"], 3);
    owner.dispose().await.unwrap();
    f.close().await;
}

/// A relative path belongs to the session's working directory, which the
/// runtime freezes into the call before rewrite. Without it the path would be
/// resolved against the directory the process was started from.
#[tokio::test]
async fn a_relative_path_resolves_in_the_session_directory() {
    let f = Fixture::new().await;
    let language = Arc::new(StubLanguage::default());
    *language.connected.lock().unwrap() = true;
    let owner = mount(&f, language.clone(), true).await;
    let selected = f.main.join("session-project");

    let mut request = f.call_context().request().clone();
    request.workspace_id = Some(selected.to_str().unwrap().to_owned().into());
    let context = ToolCallContext::new(request, f.policy()).unwrap();
    let input = call(
        LSP_TOOL_NAME,
        json!({"operation":"goToDefinition","filePath": "src/lib.rs", "line":4, "character":2}),
    );
    let ToolPreparation::Ready(prepared) = f.service.prepare(input, context).await.unwrap() else {
        panic!("expected an LSP call");
    };
    f.service.invoke(prepared).await.unwrap();

    assert_eq!(
        *language.paths.lock().unwrap(),
        vec![selected.join("src").join("lib.rs")],
        "the relative path must be resolved against the session directory"
    );
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn incoming_calls_first_prepares_the_hierarchy_then_expands_it() {
    let f = Fixture::new().await;
    let language = Arc::new(StubLanguage::default());
    *language.connected.lock().unwrap() = true;
    language.items.lock().unwrap().push(item("target"));
    language.edges.lock().unwrap().push(CallEdge {
        item: item("caller"),
    });
    let owner = mount(&f, language, true).await;

    let invocation = f
        .invoke(call(
            LSP_TOOL_NAME,
            json!({"operation":"incomingCalls","filePath": f.main.join("lib.rs"), "line":4, "character":1}),
        ))
        .await;
    let out = result(&invocation);
    assert!(out.content.contains("caller"), "{}", out.content);
    assert!(out.content.contains("1 call(s)"), "{}", out.content);

    let invocation = f
        .invoke(call(
            LSP_TOOL_NAME,
            json!({"operation":"prepareCallHierarchy","filePath": f.main.join("lib.rs"), "line":4, "character":1}),
        ))
        .await;
    let out = result(&invocation);
    assert!(out.content.contains("target"), "{}", out.content);
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn document_symbols_are_projected_with_nested_children() {
    let f = Fixture::new().await;
    let language = Arc::new(StubLanguage::default());
    *language.connected.lock().unwrap() = true;
    language.symbols.lock().unwrap().push(Symbol {
        name: "outer".into(),
        kind: "function".into(),
        location: Some(location(&f.main.join("lib.rs").to_string_lossy(), 1)),
        children: vec![Symbol {
            name: "inner".into(),
            kind: "variable".into(),
            location: Some(location(&f.main.join("lib.rs").to_string_lossy(), 2)),
            children: Vec::new(),
        }],
    });
    let owner = mount(&f, language, true).await;

    let invocation = f
        .invoke(call(
            LSP_TOOL_NAME,
            json!({"operation":"documentSymbol","filePath": f.main.join("lib.rs")}),
        ))
        .await;
    let out = result(&invocation);
    let structured = out.structured.as_ref().unwrap();
    assert_eq!(structured["result_count"], 2);
    assert_eq!(structured["symbols"][0]["children"][0]["name"], "inner");
    owner.dispose().await.unwrap();
    f.close().await;
}

#[tokio::test]
async fn a_workspace_symbol_query_needs_no_file_path() {
    let f = Fixture::new().await;
    let language = Arc::new(StubLanguage::default());
    *language.connected.lock().unwrap() = true;
    language.symbols.lock().unwrap().push(Symbol {
        name: "example".into(),
        kind: "function".into(),
        location: Some(location(&f.main.join("lib.rs").to_string_lossy(), 0)),
        children: Vec::new(),
    });
    let owner = mount(&f, language, true).await;

    let invocation = f
        .invoke(call(
            LSP_TOOL_NAME,
            json!({"operation":"workspaceSymbol","query":"example"}),
        ))
        .await;
    let out = result(&invocation);
    assert!(out.content.contains("example"), "{}", out.content);
    owner.dispose().await.unwrap();
    f.close().await;
}
