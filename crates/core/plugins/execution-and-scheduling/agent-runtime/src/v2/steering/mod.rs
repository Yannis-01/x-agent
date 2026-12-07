//! 插队（steering）输入。
//!
//! 插队输入不等待当前 Run 结束，而是在当前 Run 的下一轮上下文装配时一次性注入。
//! 队列与出队属于 Runtime：Loop 只在装配阶段发布 `context/attachments` waterfall，
//! 不认识插队语义；附件的序列化与会话写入由上下文插件的注入入口统一完成。
//!
//! - [`queue`]：两条输入队列（排队 / 插队）的插入、出队与转移规则；
//! - [`listener`]：`context/attachments` 监听器，把插队输入转成 `Steer` 附件；
//! - [`serializer`]：`Steer` 附件的会话消息序列化。

pub(in crate::v2) mod listener;
pub(in crate::v2) mod queue;
pub(in crate::v2) mod serializer;
