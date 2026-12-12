mod skill_list;
pub use skill_list::SKILL_LIST;
mod skill_remove;
pub use skill_remove::SKILL_REMOVE;
mod skill_add;
pub use skill_add::SKILL_ADD;
mod skill_exists;
pub use skill_exists::SKILL_EXISTS;
mod skill_disable;
pub use skill_disable::SKILL_DISABLE;
mod skill_enable;
pub use skill_enable::SKILL_ENABLE;
mod skill_validate;
pub use skill_validate::SKILL_VALIDATE;
mod skill_extensions;
pub use skill_extensions::{SKILL_DETAIL, SLASH_COMMAND_EXECUTE, SLASH_COMMAND_LIST};
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &SKILL_LIST,
    &SKILL_REMOVE,
    &SKILL_ADD,
    &SKILL_EXISTS,
    &SKILL_DISABLE,
    &SKILL_ENABLE,
    &SKILL_VALIDATE,
    &SKILL_DETAIL,
    &SLASH_COMMAND_LIST,
    &SLASH_COMMAND_EXECUTE,
];
