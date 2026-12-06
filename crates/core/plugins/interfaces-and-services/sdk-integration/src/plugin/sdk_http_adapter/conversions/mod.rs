use super::ForwardRoute;

/// Commented examples of forwarding SDK question operations.
pub mod question;

/// Returns the forwarding rules enabled in production.
pub fn routes() -> Vec<ForwardRoute> {
    Vec::new()
}
