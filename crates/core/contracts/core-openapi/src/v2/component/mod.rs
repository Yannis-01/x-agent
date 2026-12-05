mod component_check;
pub use component_check::COMPONENT_CHECK;
mod component_list;
pub use component_list::COMPONENT_LIST;
mod component_install;
pub use component_install::COMPONENT_INSTALL;
mod component_enable;
pub use component_enable::COMPONENT_ENABLE;
mod component_disable;
pub use component_disable::COMPONENT_DISABLE;
pub const CONTRACTS: &[&crate::Contract] = &[
    &COMPONENT_CHECK,
    &COMPONENT_LIST,
    &COMPONENT_INSTALL,
    &COMPONENT_ENABLE,
    &COMPONENT_DISABLE,
];
