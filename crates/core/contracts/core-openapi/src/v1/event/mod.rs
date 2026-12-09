mod event_subscribe;
pub use event_subscribe::EVENT_SUBSCRIBE;
mod event_snapshot;
pub use event_snapshot::EVENT_SNAPSHOT;
pub const CONTRACTS: &[&crate::Contract] = &[&EVENT_SUBSCRIBE, &EVENT_SNAPSHOT];
