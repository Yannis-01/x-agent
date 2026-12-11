//! session-meta-title 的数据结构与错误类型。

/// 标题插件写入会话元数据时使用的写入方名。
///
/// `SessionMetaApi::get_session_metas` 返回的快照按 `(plugin_name, name)` 索引；需要读标题字段的
/// 消费方用这个常量而不是字面量，避免写入方改名后读不到。
pub const TITLE_PLUGIN_NAME: &str = "session-meta-title";

/// 首条 prompt 在元数据里的字段名。
///
/// 它在首次轮次开始时由标题插件写一次，之后不覆盖；`session.children` 用它填充
/// `firstPrompt`，缺失时按"没有"处理。
pub const FIRST_PROMPT: &str = "first_prompt";

/// 标题修改的来源。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TitleSource {
    User,
    Auto,
}
