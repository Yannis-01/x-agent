use super::*;
use std::path::PathBuf;

struct Fixed {
    connected: bool,
    locations: Option<Vec<SymbolLocation>>,
    symbols: Option<Vec<Symbol>>,
    items: Option<Vec<CallHierarchyItem>>,
    edges: Option<Vec<CallEdge>>,
}
impl LanguageService for Fixed {
    fn is_connected(&self) -> bool {
        self.connected
    }
    fn definition(
        &self,
        _path: &std::path::Path,
        _position: LspPosition,
    ) -> Option<Vec<SymbolLocation>> {
        self.locations.clone()
    }
    fn references(
        &self,
        _path: &std::path::Path,
        _position: LspPosition,
    ) -> Option<Vec<SymbolLocation>> {
        self.locations.clone()
    }
    fn hover(&self, _path: &std::path::Path, _position: LspPosition) -> Option<Hover> {
        Some(Hover {
            contents: "fn example() -> i32".into(),
        })
    }
    fn document_symbols(&self, _path: &std::path::Path) -> Option<Vec<Symbol>> {
        self.symbols.clone()
    }
    fn workspace_symbols(&self, _query: &str) -> Option<Vec<Symbol>> {
        self.symbols.clone()
    }
    fn implementation(
        &self,
        _path: &std::path::Path,
        _position: LspPosition,
    ) -> Option<Vec<SymbolLocation>> {
        self.locations.clone()
    }
    fn call_hierarchy_prepare(
        &self,
        _path: &std::path::Path,
        _position: LspPosition,
    ) -> Option<Vec<CallHierarchyItem>> {
        self.items.clone()
    }
    fn incoming_calls(&self, _item: &CallHierarchyItem) -> Option<Vec<CallEdge>> {
        self.edges.clone()
    }
    fn outgoing_calls(&self, _item: &CallHierarchyItem) -> Option<Vec<CallEdge>> {
        self.edges.clone()
    }
    fn did_change(&self, _path: &std::path::Path) {}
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

#[test]
fn a_missing_server_becomes_guidance_text_and_an_unconnected_service_is_degraded() {
    let service = Fixed {
        connected: true,
        locations: None,
        symbols: None,
        items: None,
        edges: None,
    };
    let output = locations(
        LspOperation::GoToDefinition,
        service.definition(Path::new("/work/a.rs"), LspPosition::default()),
        &IgnoreNone,
    );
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

    let service = Fixed {
        connected: false,
        locations: Some(vec![location("/work/a.rs", 1)]),
        symbols: None,
        items: None,
        edges: None,
    };
    assert!(!service.is_connected());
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
