mod review_local_review;
pub use review_local_review::REVIEW_LOCAL_REVIEW;
mod review_events;
pub use review_events::REVIEW_EVENTS;
mod review_cancel;
pub use review_cancel::REVIEW_CANCEL;
pub const CONTRACTS: &[&crate::Contract] = &[&REVIEW_LOCAL_REVIEW, &REVIEW_EVENTS, &REVIEW_CANCEL];
