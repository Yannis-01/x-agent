use super::*;
use language_service_contracts::{LanguageFuture, LspResult};
use std::path::PathBuf;

struct Fixed {
    connected: bool,
    locations: Option<Vec<SymbolLocation>>,
    symbols: Option<Vec<Symbol>>,
    items: Option<Vec<CallHierarchyItem>>,
    edges: Option<Vec<CallEdge>>,
}
impl LanguageService for Fixed {
    fn is_connected<'a>(&'a self, _path: &std::path::Path) -> LanguageFuture<'a, bool> {
        Box::pin(std::future::ready(self.connected))
    }
    fn definition<'a>(
        &'a self,
        _path: &std::path::Path,
        _position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>> {
        Box::pin(std::future::ready(self.locations.clone().map(Ok)))
    }
    fn references<'a>(
        &'a self,
        _path: &std::path::Path,
        _position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>> {
        Box::pin(std::future::ready(self.locations.clone().map(Ok)))
    }
    fn hover<'a>(
        &'a self,
        _path: &std::path::Path,
        _position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Hover>> {
        Box::pin(std::future::ready(Some(Ok(Hover {
            contents: "fn example() -> i32".into(),
        }))))
    }
    fn document_symbols<'a>(
        &'a self,
        _path: &std::path::Path,
    ) -> LanguageFuture<'a, LspResult<Vec<Symbol>>> {
        Box::pin(std::future::ready(self.symbols.clone().map(Ok)))
    }
    fn workspace_symbols<'a>(
        &'a self,
        _directory: &std::path::Path,
        _query: &'a str,
    ) -> LanguageFuture<'a, LspResult<Vec<Symbol>>> {
        Box::pin(std::future::ready(self.symbols.clone().map(Ok)))
    }
    fn implementation<'a>(
        &'a self,
        _path: &std::path::Path,
        _position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>> {
        Box::pin(std::future::ready(self.locations.clone().map(Ok)))
    }
    fn call_hierarchy_prepare<'a>(
        &'a self,
        _path: &std::path::Path,
        _position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<CallHierarchyItem>>> {
        Box::pin(std::future::ready(self.items.clone().map(Ok)))
    }
    fn incoming_calls<'a>(
        &'a self,
        _item: &'a CallHierarchyItem,
    ) -> LanguageFuture<'a, LspResult<Vec<CallEdge>>> {
        Box::pin(std::future::ready(self.edges.clone().map(Ok)))
    }
    fn outgoing_calls<'a>(
        &'a self,
        _item: &'a CallHierarchyItem,
    ) -> LanguageFuture<'a, LspResult<Vec<CallEdge>>> {
        Box::pin(std::future::ready(self.edges.clone().map(Ok)))
    }
    fn did_change<'a>(&'a self, _path: &std::path::Path) -> LanguageFuture<'a, ()> {
        Box::pin(std::future::ready(()))
    }
}

struct IgnoreAll;
impl Gitignore for IgnoreAll {
    fn is_ignored(&self, paths: &[PathBuf]) -> Vec<bool> {
        vec![true; paths.len()]
    }
}

struct IgnoreNone;
impl Gitignore for IgnoreNone {
    fn is_ignored(&self, paths: &[PathBuf]) -> Vec<bool> {
        vec![false; paths.len()]
    }
}

fn location(path: &str, line: u32) -> SymbolLocation {
    SymbolLocation {
        path: PathBuf::from(path),
        position: Some(LspPosition { line, character: 4 }),
    }
}

fn item(name: &str) -> CallHierarchyItem {
    CallHierarchyItem {
        name: name.into(),
        kind: "function".into(),
        location: location("/work/lib.rs", 2),
        range: [1, 0, 2, 1],
        selection_range: [1, 4, 1, 10],
    }
}

#[test]
fn every_operation_round_trips_through_its_wire_name() {
    for operation in LspOperation::ALL {
        let json = serde_json::to_value(operation).unwrap();
        assert_eq!(json, json!(operation.as_str()));
        let back: LspOperation = serde_json::from_value(json).unwrap();
        assert_eq!(back, operation);
    }
    assert_eq!(LspOperation::ALL.len(), 9);
}

#[test]
fn parse_requires_a_position_for_positional_operations() {
    let operation: LspOperation = serde_json::from_value(json!("documentSymbol")).unwrap();
    assert_eq!(operation, LspOperation::DocumentSymbol);
    assert!(
        parse(&json!({"operation":"hover","filePath":"/work/a.rs","line":0,"character":1}))
            .is_err()
    );
    assert!(parse(&json!({"operation":"hover","filePath":"/work/a.rs","line":1})).is_err());
    assert!(parse(&json!({"operation":"hover","line":1,"character":1})).is_err());
    assert!(parse(&json!({"operation":"workspaceSymbol","filePath":"/work/a.rs"})).is_err());
    let document = parse(&json!({"operation":"documentSymbol","filePath":"/work/a.rs"}));
    assert!(document.is_ok(), "{document:?}");
    let workspace = parse(&json!({"operation":"workspaceSymbol","query":"example"}));
    assert!(workspace.is_ok(), "{workspace:?}");
    assert_eq!(workspace.unwrap().operation, LspOperation::WorkspaceSymbol);
    assert!(
        parse(
            &json!({"operation":"hover","filePath":"/work/a.rs","line":1,"character":1,"extra":1})
        )
        .is_err()
    );
}

#[test]
fn rewrite_freezes_an_absolute_path_and_preserves_the_query() {
    let options = LspOptions::new(PathBuf::from(if cfg!(windows) {
        "C:\\work"
    } else {
        "/work"
    }));
    let effective = rewrite(
        json!({"operation":"workspaceSymbol","query":"example"}),
        &options,
    )
    .unwrap();
    assert_eq!(effective["operation"], json!("workspaceSymbol"));
    assert_eq!(effective["query"], json!("example"));
    assert!(effective.get("filePath").is_none());

    let effective = rewrite(
        json!({"operation":"hover","filePath":"src/lib.rs","line":3,"character":5}),
        &options,
    )
    .unwrap();
    assert!(effective["filePath"].as_str().unwrap().ends_with("lib.rs"));
    assert!(
        effective["filePath"]
            .as_str()
            .unwrap()
            .contains(if cfg!(windows) { "C:\\" } else { "/work" })
    );
    assert_eq!(validate_effective(&effective), Ok(()));
    assert!(
        validate_effective(
            &json!({"operation":"hover","filePath":"relative.rs","line":1,"character":1})
        )
        .is_err()
    );
}

#[test]
fn gitignore_filtering_drops_ignored_locations_in_batches() {
    let locations = (0..LSP_GITIGNORE_BATCH + 3)
        .map(|index| location(&format!("/work/f{index}.rs"), 1))
        .collect::<Vec<_>>();
    assert!(filter_locations(locations.clone(), &IgnoreAll).is_empty());
    assert_eq!(
        filter_locations(locations, &IgnoreNone).len(),
        LSP_GITIGNORE_BATCH + 3
    );
    assert!(filter_locations(Vec::new(), &IgnoreAll).is_empty());
}

#[tokio::test]
async fn a_missing_server_becomes_guidance_text_and_an_unconnected_service_is_degraded() {
    let service = Fixed {
        connected: true,
        locations: None,
        symbols: None,
        items: None,
        edges: None,
    };
    let found = service
        .definition(Path::new("/work/a.rs"), LspPosition::default())
        .await;
    let output = match settle(found) {
        Settled::Missing => None,
        Settled::Failed(error) => Some(failed(LspOperation::GoToDefinition, error)),
        Settled::Found(found) => locations(LspOperation::GoToDefinition, Some(found), &IgnoreNone),
    };
    assert!(output.is_none(), "a missing server is signalled by None");
    assert!(
        render_result(&Output {
            operation: LspOperation::GoToDefinition,
            result: "No LSP server available for file type: rs".into(),
            symbols: Vec::new(),
            result_count: 0,
            file_count: 0,
            error: None,
        })
        .contains("No LSP server available")
    );

    // 服务器处理了请求但返回错误时，原因进入 `error` 字段，结果被标记为失败。
    let error = failed(
        LspOperation::GoToDefinition,
        "-32603: internal error".into(),
    );
    assert_eq!(error.error.as_deref(), Some("-32603: internal error"));
    assert_eq!(error.result, "The language server reported an error");
    // 对模型呈现时，错误原因就是结果内容，并且这次调用被标记为失败。
    let presented = describe(&ToolRawOutput::new(serde_json::to_value(&error).unwrap())).unwrap();
    assert_eq!(presented.content, "-32603: internal error");
    assert!(presented.is_error);

    let service = Fixed {
        connected: false,
        locations: Some(vec![location("/work/a.rs", 1)]),
        symbols: None,
        items: None,
        edges: None,
    };
    assert!(!service.is_connected(Path::new("/work/a.rs")).await);
}

#[test]
fn location_results_report_one_based_positions_and_unique_files() {
    let found = vec![
        location("/work/a.rs", 0),
        location("/work/a.rs", 9),
        location("/work/b.rs", 4),
    ];
    let output = locations(LspOperation::FindReferences, Some(found), &IgnoreNone).unwrap();
    assert_eq!(output.result_count, 3);
    assert_eq!(output.file_count, 2);
    assert_eq!(output.symbols[0].line, Some(1));
    assert_eq!(output.symbols[1].line, Some(10));
    assert_eq!(output.symbols[2].path.as_deref(), Some("/work/b.rs"));
    assert!(output.result.contains("3 result(s)"));
}

#[test]
fn call_hierarchies_count_their_items_and_files() {
    let output = call_items(
        LspOperation::PrepareCallHierarchy,
        Some(vec![item("alpha"), item("beta")]),
    )
    .unwrap();
    assert_eq!(output.result_count, 2);
    assert_eq!(output.file_count, 1);
    assert!(output.result.contains("2 call hierarchy item(s)"));

    let output = call_edges(
        LspOperation::IncomingCalls,
        Some(vec![CallEdge {
            item: item("caller"),
        }]),
    )
    .unwrap();
    assert_eq!(output.result_count, 1);
    assert!(output.result.contains("1 call(s)"));
    assert!(render_result(&output).contains("caller function /work/lib.rs:3:5"));
}

#[test]
fn document_symbols_are_counted_with_their_nested_children() {
    let symbol = Symbol {
        name: "outer".into(),
        kind: "function".into(),
        location: Some(location("/work/a.rs", 1)),
        children: vec![Symbol {
            name: "inner".into(),
            kind: "variable".into(),
            location: Some(location("/work/a.rs", 2)),
            children: Vec::new(),
        }],
    };
    let output = symbols(
        LspOperation::DocumentSymbol,
        Some(vec![symbol]),
        &IgnoreNone,
    )
    .unwrap();
    assert_eq!(output.result_count, 2);
    assert_eq!(output.symbols[0].children.len(), 1);
    assert_eq!(output.symbols[0].line, Some(2));
}

#[test]
fn options_require_an_absolute_directory_and_a_finite_poll() {
    let mut options = LspOptions::new(PathBuf::from(if cfg!(windows) {
        "C:\\work"
    } else {
        "/work"
    }));
    assert!(options.validate().is_ok());
    options.cancellation_poll = Duration::ZERO;
    assert!(options.validate().is_err());
    assert!(
        LspOptions::new(PathBuf::from("relative"))
            .validate()
            .is_err()
    );
}
