//! 语言服务宿主向进程内发布的事件。

use cordis_rs::Event;

/// 某个工作目录的语言服务状态发生了变化。对外投影成 `lsp.updated`。
#[derive(Clone, Debug, PartialEq)]
pub struct LspUpdatedEvent {
    pub properties: LspUpdatedProperties,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LspStatus {
    Initialized,
    Reinitializing,
    Shutdown,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LspUpdatedProperties {
    /// 这次变化所属的工作目录。
    pub workspace: String,
    pub status: LspStatus,
    /// 仅 `Failed` 时给出，说明原因；不包含本机路径。
    pub error: Option<String>,
}

impl Event for LspUpdatedEvent {
    const NAME: &'static str = "lsp.updated";
    type Args = LspUpdatedProperties;
    type Output = ();
}
