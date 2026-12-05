pub mod agent;
pub mod app;
pub mod assets;
pub mod auth;
pub mod command;
pub mod component;
pub mod config;
pub mod cron;
pub mod event;
pub mod feed;
pub mod feedback;
pub mod find;
pub mod global;
pub mod hooks;
pub mod insights;
pub mod instance;
pub mod log;
pub mod market;
pub mod marketplace;
pub mod mcp;
pub mod memory;
pub mod model;
pub mod obs;
pub mod perf;
pub mod permission;
pub mod plugin;
pub mod prompt;
pub mod provider;
pub mod question;
pub mod review;
pub mod sandbox;
pub mod server;
pub mod session;
pub mod skill;
pub mod task;
pub mod team;
pub mod update;
pub mod web;
pub mod workflow;
pub mod workspace;
pub mod worktree;
pub(super) const DOMAINS: &[&[&crate::Contract]] = &[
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
