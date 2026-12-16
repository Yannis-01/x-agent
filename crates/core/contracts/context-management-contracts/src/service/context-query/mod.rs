//! `/context` 查询的返回前 waterfall 契约。
//!
//! 端点把即将返回的响应 JSON 作为 `args` 派发，订阅方（例如 compact-auto）可以就地补齐
//! 自己负责的字段；没有订阅方时原样返回。

use cordis_rs::Event;
use serde_json::Value;

/// `session.context` 查询结果的返回前 waterfall `session-management/post/context/query`。
///
/// `Args` 与 `Output` 都是响应 JSON 本身：订阅方拿到完整响应体，可读可改，改完交给下一层。
pub struct ContextQueryResultEvent;

impl Event for ContextQueryResultEvent {
    const NAME: &'static str = "session-management/post/context/query";
    type Args = Value;
    type Output = Value;
}
