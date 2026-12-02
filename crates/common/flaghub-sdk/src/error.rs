//! Errors surfaced by SDK construction; evaluation and refresh never return errors (§8.5).

/// Reasons SDK construction or lifecycle start can fail.
#[derive(Debug, thiserror::Error)]
pub enum InitError {
    /// The backend URL could not be parsed.
    #[error("invalid FlagHub backend URL")]
    InvalidUrl,
    /// The project credential is not a valid HTTP header value.
    #[error("invalid FlagHub project credential")]
    InvalidKey,
    /// The account token is not a valid HTTP header value.
    #[error("invalid FlagHub account credential")]
    InvalidToken,
    /// The HTTP client could not be built.
    #[error("could not initialize the FlagHub HTTP client")]
    HttpClient,
    /// A refresh loop was started outside a Tokio runtime.
    #[error("FlagHub lifecycle requires a Tokio runtime")]
    NoRuntime,
}
