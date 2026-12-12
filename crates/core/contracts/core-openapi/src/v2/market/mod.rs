mod market_packages_list;
pub use market_packages_list::MARKET_PACKAGES_LIST;
mod market_packages_install;
pub use market_packages_install::MARKET_PACKAGES_INSTALL;
mod market_agent_center_url;
pub use market_agent_center_url::MARKET_AGENT_CENTER_URL;
/// V2 契约目录收录的市场插件包与 AgentCenter 门户操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &MARKET_PACKAGES_LIST,
    &MARKET_PACKAGES_INSTALL,
    &MARKET_AGENT_CENTER_URL,
];
