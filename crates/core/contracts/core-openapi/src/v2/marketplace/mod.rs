mod marketplace_auto_update;
pub use marketplace_auto_update::MARKETPLACE_AUTO_UPDATE;
mod marketplace_list;
pub use marketplace_list::MARKETPLACE_LIST;
mod marketplace_add;
pub use marketplace_add::MARKETPLACE_ADD;
mod marketplace_detail;
pub use marketplace_detail::MARKETPLACE_DETAIL;
mod marketplace_remove;
pub use marketplace_remove::MARKETPLACE_REMOVE;
mod marketplace_plugin_detail;
pub use marketplace_plugin_detail::MARKETPLACE_PLUGIN_DETAIL;
mod marketplace_refresh;
pub use marketplace_refresh::MARKETPLACE_REFRESH;
/// V2 契约目录收录的插件市场源与插件详情操作。
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &MARKETPLACE_AUTO_UPDATE,
    &MARKETPLACE_LIST,
    &MARKETPLACE_ADD,
    &MARKETPLACE_DETAIL,
    &MARKETPLACE_REMOVE,
    &MARKETPLACE_PLUGIN_DETAIL,
    &MARKETPLACE_REFRESH,
];
