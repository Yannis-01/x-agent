pub mod app;
pub mod auth;
pub mod command;
pub mod config;
pub mod event;
pub mod find;
pub mod global;
pub mod instance;
pub mod mcp;
pub mod models;
pub mod permission;
pub mod prompt;
pub mod question;
pub mod server;
pub mod session;
pub mod skill;
pub mod workspace;
pub(super) const DOMAINS: &[&[&crate::SdkContract]] = &[
    app::CONTRACTS,
    auth::CONTRACTS,
    command::CONTRACTS,
    config::CONTRACTS,
    event::CONTRACTS,
    find::CONTRACTS,
    global::CONTRACTS,
    instance::CONTRACTS,
    mcp::CONTRACTS,
    models::CONTRACTS,
    permission::CONTRACTS,
    prompt::CONTRACTS,
    question::CONTRACTS,
    server::CONTRACTS,
    session::CONTRACTS,
    skill::CONTRACTS,
    workspace::CONTRACTS,
];
