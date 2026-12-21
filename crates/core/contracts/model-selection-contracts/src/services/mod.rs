//! In-process Service slots of this unit; each slot wraps a domain port.

mod catalog_refresh;
pub mod model_selection;

pub use catalog_refresh::CatalogRefreshActivity;
pub use model_selection::*;
