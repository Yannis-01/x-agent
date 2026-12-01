mod auth_login;
pub use auth_login::AUTH_LOGIN;
mod auth_login_mfa;
pub use auth_login_mfa::AUTH_LOGIN_MFA;
mod auth_status;
pub use auth_status::AUTH_STATUS;
mod auth_validate;
pub use auth_validate::AUTH_VALIDATE;
mod auth_set_x_auth_token;
pub use auth_set_x_auth_token::AUTH_SET_X_AUTH_TOKEN;
pub const CONTRACTS: &[&crate::Contract] = &[
    &AUTH_LOGIN,
    &AUTH_LOGIN_MFA,
    &AUTH_STATUS,
    &AUTH_VALIDATE,
    &AUTH_SET_X_AUTH_TOKEN,
];
