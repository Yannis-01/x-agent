//! Provider-neutral web access port and its Cordis Service slot.
//!
//! Search and fetch share one seam so provider selection, errors and product
//! configuration have one owner. The tool layer consumes [`WebRuntime`]; the
//! concrete backends are registered by provider plugins and stay swappable.

mod runtime;
mod types;

pub use runtime::*;
pub use types::*;
