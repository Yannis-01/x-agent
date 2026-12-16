//! Embedded inspector documents.

/// Navigation shell served at `/`.
pub(crate) const SHELL: &str = include_str!("../../assets/inspector-shell.html");

/// Network monitoring page served at `/pages/network`.
pub(crate) const NETWORK: &str = include_str!("../../assets/inspector-network.html");

#[cfg(test)]
#[path = "../../tests/unit/inspector/assets.rs"]
mod tests;
