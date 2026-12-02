mod session_prompt_status;
pub use session_prompt_status::SESSION_PROMPT_STATUS;
mod session_abort;
pub use session_abort::SESSION_ABORT;
mod session_prompt_async;
pub use session_prompt_async::SESSION_PROMPT_ASYNC;
pub const CONTRACTS: &[&crate::Contract] = &[
    &SESSION_PROMPT_STATUS,
    &SESSION_ABORT,
    &SESSION_PROMPT_ASYNC,
];
