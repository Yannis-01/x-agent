//! 共享测试基座：内存假服务、团队持久化装配、成员生命周期装配、最小多形态派发装配与 Cordis
//! 服务挂载基座；本目录不放 `#[test]`。
//!
//! [`fake_services`] 放上游服务的替身（运行、会话与真实分叉脚本、定义目录、任务运行时，团队
//! 持久化用的磁盘文件系统、JSONL 与会话元数据，以及装配用的工具运行时、附件服务与特性开关），
//! [`fake_task_jobs`] 是任务注册表端口的脚本化替身（适配器与装配两处共用），[`fake_http`] 记录
//! HTTP 路由注册项并交回路由器供用例直接派发，[`harness`]
//! 把门控、定义层、派发层与三种执行实现装成一条可用的派发链路，[`team`] 把团队档案层与消息箱层
//! 装在同一个临时目录上，[`member`] 在同一份临时目录上再装出成员台账与生命周期层，[`coordinator`]
//! 在同一份临时目录上装出团队协调器（及其关闭协调器与孤儿回收器），[`agent`] 只造
//! `AgentSnapshot` 的形状供存活判定的用例使用，[`cordis`] 提供把替身发布成 Cordis 服务的最小插件。
//!
//! 基座按"后续结果汇总、恢复、团队编排与协调器任务也会复用"来写：单个测试目标通常只用到其中
//! 一部分方法，未用到的辅助会被 `dead_code` 点名，因此在模块级统一允许——这些不是生产代码。

#![allow(dead_code)]

pub mod agent;
pub mod coordinator;
pub mod cordis;
pub mod fake_http;
pub mod fake_services;
pub mod fake_task_jobs;
pub mod harness;
pub mod member;
pub mod shutdown;
pub mod team;
