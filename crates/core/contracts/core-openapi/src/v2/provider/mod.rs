mod provider_add;
pub use provider_add::PROVIDER_ADD;
mod provider_edit;
pub use provider_edit::PROVIDER_EDIT;
mod provider_delete;
pub use provider_delete::PROVIDER_DELETE;
mod provider_model_add;
pub use provider_model_add::PROVIDER_MODEL_ADD;
mod provider_model_edit;
pub use provider_model_edit::PROVIDER_MODEL_EDIT;
mod provider_model_delete;
pub use provider_model_delete::PROVIDER_MODEL_DELETE;
mod provider_test_contract;
pub use provider_test_contract::PROVIDER_TEST;
mod provider_auth_set;
pub use provider_auth_set::PROVIDER_AUTH_SET;
mod provider_auth_remove;
pub use provider_auth_remove::PROVIDER_AUTH_REMOVE;
mod provider_auth_get;
pub use provider_auth_get::PROVIDER_AUTH_GET;
mod provider_disable;
pub use provider_disable::PROVIDER_DISABLE;
mod provider_enable;
pub use provider_enable::PROVIDER_ENABLE;
pub const CONTRACTS: &[&crate::SdkContract] = &[
    &PROVIDER_ADD,
    &PROVIDER_EDIT,
    &PROVIDER_DELETE,
    &PROVIDER_MODEL_ADD,
    &PROVIDER_MODEL_EDIT,
    &PROVIDER_MODEL_DELETE,
    &PROVIDER_TEST,
    &PROVIDER_AUTH_SET,
    &PROVIDER_AUTH_REMOVE,
    &PROVIDER_AUTH_GET,
    &PROVIDER_DISABLE,
    &PROVIDER_ENABLE,
];
