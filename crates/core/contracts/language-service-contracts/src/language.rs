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
    /// 条目在整个文件里的范围，四个数依次是起止的行和列。
    pub range: [u32; 4],
    /// 名称本身所在的范围；服务器要求后续请求原样带回，缺失时请求会被拒绝。
    pub selection_range: [u32; 4],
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

/// 按调用解析当前语言服务的句柄。
///
/// 宿主每次重新挂载都会发布一个新的服务槽。消费方如果在装配时保存服务对象，
/// 之后会一直连到已退役的那一版宿主上；句柄在每次调用时重新查找，所以总是
/// 得到当前生效的服务。宿主尚未发布或已经撤回时，[`Self::get`] 返回 [`None`]。
#[derive(Clone)]
pub struct LanguageServiceHandle {
    context: cordis_rs::Context,
}

impl LanguageServiceHandle {
    /// 用一个能看见服务槽的上下文构造句柄。
    pub fn new(context: cordis_rs::Context) -> Self {
        Self { context }
    }

    /// 取当前生效的语言服务；宿主未发布时返回空。
    pub fn get(&self) -> Option<SharedLanguageService> {
        let slot = self.context.get::<LanguageServiceSlot>().ok()?;
        // 服务槽只是一个稳定的容器，取出其中的共享引用即可；真正的业务调用
        // 发生在返回的服务对象上，不经过这次读取。
        Some(slot.call(|slot, _| Arc::clone(&slot.0)).ok()?)
    }
}

/// `LanguageService` 的 Cordis 服务槽。宿主发布它，`LSP` 工具按名查找。
#[derive(Clone)]
pub struct LanguageServiceSlot(pub SharedLanguageService);

impl cordis_rs::Service for LanguageServiceSlot {
    const NAME: &'static str = "codeagent.language-service";
}
