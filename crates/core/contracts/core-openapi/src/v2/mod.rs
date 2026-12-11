/// Agent 安装与自定义配置的 V2 API 契约。
pub mod agent;
pub mod app;
/// OpenCode 资产扫描与迁移的 V2 API 契约。
pub mod assets;
pub mod auth;
pub mod command;
/// 扩展组件安装与启停的 V2 API 契约。
pub mod component;
pub mod config;
pub mod cron;
pub mod event;
/// 信息流条目查询的 V2 API 契约。
pub mod feed;
/// 客户端反馈数据采集的 V2 API 契约。
pub mod feedback;
pub mod find;
pub mod global;
/// Hook 配置查询的 V2 API 契约。
pub mod hooks;
/// 会话洞察报告的 V2 API 契约。
pub mod insights;
pub mod instance;
/// 会话运行日志上传的 V2 API 契约。
pub mod log;
/// 市场插件包与 AgentCenter 门户的 V2 API 契约。
pub mod market;
/// 插件市场源与插件详情的 V2 API 契约。
pub mod marketplace;
pub mod mcp;
/// 项目记忆文件管理的 V2 API 契约。
pub mod memory;
/// 模型额度与工作区模型状态的 V2 API 契约。
pub mod model;
/// 本地可观测性服务的 V2 API 契约。
pub mod obs;
/// 性能监控与热点分析的 V2 API 契约。
pub mod perf;
pub mod permission;
pub mod plugin;
pub mod prompt;
pub mod provider;
pub mod question;
/// 本地代码审查与进度订阅的 V2 API 契约。
pub mod review;
/// 沙箱配置与初始化的 V2 API 契约。
pub mod sandbox;
pub mod server;
pub mod session;
pub mod skill;
/// 运行时任务查询与取消的 V2 API 契约。
pub mod task;
/// 团队成员管理与消息传递的 V2 API 契约。
pub mod team;
/// 版本检查、下载与安装的 V2 API 契约。
pub mod update;
/// Web 服务启动的 V2 API 契约。
pub mod web;
/// 工作流模板与运行管理的 V2 API 契约。
pub mod workflow;
pub mod workspace;
/// 工作树会话退出的 V2 API 契约。
pub mod worktree;
pub(super) const DOMAINS: &[&[&crate::SdkContract]] = &[
    agent::CONTRACTS,
    app::CONTRACTS,
    assets::CONTRACTS,
    auth::CONTRACTS,
    command::CONTRACTS,
    component::CONTRACTS,
    config::CONTRACTS,
    cron::CONTRACTS,
    event::CONTRACTS,
    feed::CONTRACTS,
    feedback::CONTRACTS,
    find::CONTRACTS,
    global::CONTRACTS,
    hooks::CONTRACTS,
    insights::CONTRACTS,
    instance::CONTRACTS,
    log::CONTRACTS,
    market::CONTRACTS,
    marketplace::CONTRACTS,
    mcp::CONTRACTS,
    memory::CONTRACTS,
    model::CONTRACTS,
    obs::CONTRACTS,
    perf::CONTRACTS,
    permission::CONTRACTS,
    plugin::CONTRACTS,
    prompt::CONTRACTS,
    provider::CONTRACTS,
    question::CONTRACTS,
    review::CONTRACTS,
    sandbox::CONTRACTS,
    server::CONTRACTS,
    session::CONTRACTS,
    skill::CONTRACTS,
    task::CONTRACTS,
    team::CONTRACTS,
    update::CONTRACTS,
    web::CONTRACTS,
    workflow::CONTRACTS,
    workspace::CONTRACTS,
    worktree::CONTRACTS,
];
