pub mod app;
pub mod auth;
pub mod command;
pub mod config;
pub mod cron;
pub mod event;
pub mod find;
pub mod global;
pub mod instance;
pub mod mcp;
pub mod permission;
pub mod plugin;
pub mod prompt;
pub mod provider;
pub mod question;
pub mod server;
pub mod session;
pub mod skill;
pub mod workspace;
pub(super) const DOMAINS: &[&[&crate::Contract]] = &[
    app::CONTRACTS,
    auth::CONTRACTS,
    command::CONTRACTS,
    config::CONTRACTS,
    cron::CONTRACTS,
    event::CONTRACTS,
    find::CONTRACTS,
    global::CONTRACTS,
    instance::CONTRACTS,
    mcp::CONTRACTS,
    permission::CONTRACTS,
    plugin::CONTRACTS,
    prompt::CONTRACTS,
    provider::CONTRACTS,
    question::CONTRACTS,
    server::CONTRACTS,
    session::CONTRACTS,
    skill::CONTRACTS,
    workspace::CONTRACTS,
];
