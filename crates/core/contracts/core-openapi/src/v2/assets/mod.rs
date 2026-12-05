mod assets_from_oc_scan;
pub use assets_from_oc_scan::ASSETS_FROM_OC_SCAN;
mod assets_from_oc_migrate;
pub use assets_from_oc_migrate::ASSETS_FROM_OC_MIGRATE;
pub const CONTRACTS: &[&crate::Contract] = &[&ASSETS_FROM_OC_SCAN, &ASSETS_FROM_OC_MIGRATE];
