mod perf_status;
pub use perf_status::PERF_STATUS;
mod perf_enable;
pub use perf_enable::PERF_ENABLE;
mod perf_disable;
pub use perf_disable::PERF_DISABLE;
mod perf_timeline;
pub use perf_timeline::PERF_TIMELINE;
mod perf_hotspots;
pub use perf_hotspots::PERF_HOTSPOTS;
pub const CONTRACTS: &[&crate::Contract] = &[
    &PERF_STATUS,
    &PERF_ENABLE,
    &PERF_DISABLE,
    &PERF_TIMELINE,
    &PERF_HOTSPOTS,
];
