//! session-meta-title 的数据结构与错误类型。

/// 标题修改的来源。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TitleSource {
    User,
    Auto,
}
