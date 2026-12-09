//! 插队（steering）输入。
//!
//! 插队输入不等待当前 Run 结束，而是在当前 Run 的下一轮上下文装配时一次性注入。
//! 队列与出队属于 Runtime：Loop 只发布 `LoopStageEvent` 阶段通知，不认识插队语义；
//! 附件的序列化与会话写入由上下文插件的注入入口统一完成。
//!
//! - [`queue`]：插队队列的插入、出队与容量规则；
//! - [`listener`]：`context/attachments` 监听器，把插队输入转成 `Steer` 附件；
//! - [`serializer`]：`Steer` 附件的会话消息序列化。

pub(in crate::v2) mod listener;
pub(in crate::v2) mod queue;
pub(in crate::v2) mod serializer;

/// 插队附件的负载：正文加上“这是 Runtime 自己产生的输入”的标注。
///
/// 附件内容是不透明 `Any`，序列化方要把它还原成会话消息；正文与 `is_mute` 标注必须一起
/// 传递，序列化服务才能写出旁路消息。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteerInput {
    /// 用户侧文本；模型只看到这段文本。
    pub text: String,
    /// 由 Runtime 自己产生（任务通知）：写入会话时放进 `Message.is_mute`，不广播消息事件。
    pub is_mute: bool,
}
