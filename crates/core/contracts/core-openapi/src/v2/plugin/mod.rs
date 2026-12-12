mod plugin_enable;
pub use plugin_enable::PLUGIN_ENABLE;
mod plugin_list;
pub use plugin_list::PLUGIN_LIST;
mod plugin_detail;
pub use plugin_detail::PLUGIN_DETAIL;
mod plugin_remove;
pub use plugin_remove::PLUGIN_REMOVE;
mod plugin_add;
pub use plugin_add::PLUGIN_ADD;
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &PLUGIN_ENABLE,
    &PLUGIN_LIST,
    &PLUGIN_DETAIL,
    &PLUGIN_REMOVE,
    &PLUGIN_ADD,
];
