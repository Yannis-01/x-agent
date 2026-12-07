//! subagent-management 插件的契约：子代理定义的领域类型、来源 Provider 和目录
//! Service 槽。
//!
//! 这里只回答“有哪些子代理、每个子代理的定义是什么”。定义的发现、解析、合并
//! 和查询由 subagent-management 插件提供；派发与执行、按定义裁剪工具、权限与
//! 模型覆盖、嵌套与并发控制都不在本契约内，由消费定义的 agent 循环侧负责。
//! 定义里的行为字段（工具、权限模式、模型等）只被解析和携带，不在这里解释。
//!
//! 与 `skill-command-contracts` 同理，这是业务插件契约：提供方和直接消费方都在
//! Core 仓内，因此放在 Core 仓、紧邻各自的插件。

pub mod subagents;
pub mod subagents_services;

pub use subagents::*;
pub use subagents_services::*;
