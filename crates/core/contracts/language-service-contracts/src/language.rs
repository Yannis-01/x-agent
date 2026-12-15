//! `LSP` 工具消费的语言能力接口。

use std::{future::Future, path::Path, pin::Pin, sync::Arc};

/// 语言服务的一次异步调用。`'s` 覆盖服务句柄和请求参数的全部借用。
pub type LanguageFuture<'s, T> = Pin<Box<dyn Future<Output = T> + Send + 's>>;

/// 零基的行与列，与 LSP 的定义一致。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LspPosition {
    pub line: u32,
    pub character: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SymbolLocation {
    pub path: std::path::PathBuf,
    /// 文件内的零基位置；服务器没有给出时为空。
    pub position: Option<LspPosition>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Symbol {
    pub name: String,
    pub kind: String,
    pub location: Option<SymbolLocation>,
    /// 文档符号树里的嵌套子项。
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

/// 一次语言服务请求的结果。外层的 `None` 表示没有负责这类文件的服务器，或它
/// 当前不可用，工具把它转成引导文本；`Some(Err)` 表示服务器处理了请求但返回
/// 了错误或超时，工具把它写进结果的 `error` 字段。
pub type LspResult<T> = Option<Result<T, String>>;

/// 宿主提供的语言能力。
///
/// 每个方法都带文件路径（工作区符号查询带目录），宿主据此找到负责该目录的
/// 服务器。方法都是异步的：首次使用某个服务器时要先启动进程并完成握手。
/// 返回的将来可以借用 `self` 和全部入参，调用方必须让它先于这些值结束。
pub trait LanguageService: Send + Sync + 'static {
    /// 是否有服务器可以处理 `path` 这类文件。没有时工具返回引导文本。
    fn is_connected<'a>(&'a self, path: &'a Path) -> LanguageFuture<'a, bool>;
    fn definition<'a>(
        &'a self,
        path: &'a Path,
        position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>>;
    fn references<'a>(
        &'a self,
        path: &'a Path,
        position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>>;
    fn hover<'a>(
        &'a self,
        path: &'a Path,
        position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Hover>>;
    fn document_symbols<'a>(&'a self, path: &'a Path)
    -> LanguageFuture<'a, LspResult<Vec<Symbol>>>;
    fn workspace_symbols<'a>(
        &'a self,
        directory: &'a Path,
        query: &'a str,
    ) -> LanguageFuture<'a, LspResult<Vec<Symbol>>>;
    fn implementation<'a>(
        &'a self,
        path: &'a Path,
        position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<SymbolLocation>>>;
    fn call_hierarchy_prepare<'a>(
        &'a self,
        path: &'a Path,
        position: LspPosition,
    ) -> LanguageFuture<'a, LspResult<Vec<CallHierarchyItem>>>;
    fn incoming_calls<'a>(
        &'a self,
        item: &'a CallHierarchyItem,
    ) -> LanguageFuture<'a, LspResult<Vec<CallEdge>>>;
    fn outgoing_calls<'a>(
        &'a self,
        item: &'a CallHierarchyItem,
    ) -> LanguageFuture<'a, LspResult<Vec<CallEdge>>>;
    /// 文件在磁盘上被改写后通知服务器：先发内容变更，再发保存通知。
    /// 文件没有在服务器上打开时什么也不做。
    fn did_change<'a>(&'a self, path: &'a Path) -> LanguageFuture<'a, ()>;
}

/// 语言服务的共享句柄。
pub type SharedLanguageService = Arc<dyn LanguageService>;

/// `LanguageService` 的 Cordis 服务槽。宿主发布它，`LSP` 工具按名查找。
#[derive(Clone)]
pub struct LanguageServiceSlot(pub SharedLanguageService);

impl cordis_rs::Service for LanguageServiceSlot {
    const NAME: &'static str = "codeagent.language-service";
}
