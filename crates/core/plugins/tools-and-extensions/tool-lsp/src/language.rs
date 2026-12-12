//! Consumption side of the host language service. The trait's canonical home
//! is the language-service host module (design open item 1); this crate only
//! declares what the LSP tool consumes.
use std::{path::PathBuf, sync::Arc};

/// A zero-based line/character position, as LSP defines it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LspPosition {
    pub line: u32,
    pub character: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SymbolLocation {
    pub path: PathBuf,
    /// Zero-based position inside the file, when the server reported one.
    pub position: Option<LspPosition>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Symbol {
    pub name: String,
    pub kind: String,
    pub location: Option<SymbolLocation>,
    /// Nested children for a document-symbol tree.
    pub children: Vec<Symbol>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hover {
    pub contents: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CallHierarchyItem {
    pub name: String,
    pub kind: String,
    pub location: SymbolLocation,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CallEdge {
    pub item: CallHierarchyItem,
}

/// Host-provided language intelligence. A provider that has no server for a
/// document returns `None`; the tool turns that into guidance text instead of
/// an error. A provider that is not connected reports it through
/// [`LanguageService::is_connected`].
pub trait LanguageService: Send + Sync + 'static {
    /// Whether any language server is connected for the workspace.
    fn is_connected(&self) -> bool;
    fn definition(
        &self,
        path: &std::path::Path,
        position: LspPosition,
    ) -> Option<Vec<SymbolLocation>>;
    fn references(
        &self,
        path: &std::path::Path,
        position: LspPosition,
    ) -> Option<Vec<SymbolLocation>>;
    fn hover(&self, path: &std::path::Path, position: LspPosition) -> Option<Hover>;
    fn document_symbols(&self, path: &std::path::Path) -> Option<Vec<Symbol>>;
    fn workspace_symbols(&self, query: &str) -> Option<Vec<Symbol>>;
    fn implementation(
        &self,
        path: &std::path::Path,
        position: LspPosition,
    ) -> Option<Vec<SymbolLocation>>;
    fn call_hierarchy_prepare(
        &self,
        path: &std::path::Path,
        position: LspPosition,
    ) -> Option<Vec<CallHierarchyItem>>;
    fn incoming_calls(&self, item: &CallHierarchyItem) -> Option<Vec<CallEdge>>;
    fn outgoing_calls(&self, item: &CallHierarchyItem) -> Option<Vec<CallEdge>>;
    /// Notify the server that a document changed on disk and that its
    /// diagnostics should be cleared. This is the `file.edited` subscriber.
    fn did_change(&self, path: &std::path::Path);
}

/// Shared handle to the host language service.
pub type SharedLanguageService = Arc<dyn LanguageService>;
