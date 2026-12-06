/// Domain-specific forwarding rules registered at startup.

use super::ForwardRoute;

/// Commented examples of forwarding SDK question operations.
pub mod question;
/// SDK session operations served by the session module.
pub mod session;

/// Returns the forwarding rules enabled in production.
pub fn routes() -> Vec<ForwardRoute> {
    let mut routes = Vec::new();
    session::register(&mut routes);
    routes
}