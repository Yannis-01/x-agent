//! Local process provider for the provider-neutral SubprocessExecutor contract.
//!
//! The application retains one [`LocalSubprocessHost`] independently of Cordis
//! generations. It supplies the capacity and cleanup observation budgets; the
//! provider has no product defaults. [`LocalSubprocessHost::executor`] returns
//! weak views, and [`LocalSubprocessExecutorPlugin`] accepts one such view as its
//! configuration. Remounting with the same Host shares the same admission pool.
//!
//! `executor` owns native process ranges, bounded capture and stoppable parent
//! pipes. Its `host` module reserves capacity before OS spawn and retains each
//! actual child, private process group/Job and IO owner until release is proved.
//! `plugin` controls generation admission and retirement; released admissions
//! leave its current ID set immediately, while failure history stays bounded.
//!
//! Successful wait/terminate completes after resource confirmation. An operation
//! error is not a quiescence receipt: an unconfirmed range keeps its Host slot
//! and owner, and generation retirement reports a cleanup failure. An ordinary
//! stdin error whose resources were released returns the slot despite the call
//! error. Shutdown closes admission permanently and observes cleanup for a finite
//! budget without shortening the request's termination grace. Unconfirmed ranges
//! are rechecked within later retirement/shutdown observation budgets, while
//! earlier operation errors remain immutable. Final Host Drop closes local IO and requests force cleanup as
//! best effort, preserving failure metadata instead of claiming successful drain.
//!
//! [`LocalSubprocessHostObserver`] retains metadata only. Retaining a view, public
//! process handle or observer never extends the explicit Host's resource lifetime.
//!
//! A parent pipe has one native owner; Unix readiness guards borrow it only
//! during a nonblocking poll. Closing that owner releases the real endpoint
//! without repolling a pending future. Separate completion receipts stay with
//! the range until each IO task actually ends, including cancellation while a
//! collector holds its JoinHandle. A stop/abort request alone never returns a slot.
//!
//! Windows confirmation reconciles the private Job's NEW association coverage
//! with retained signaled process identities or positively absent native process
//! objects. Missing coverage and denied observations preserve an unconfirmed
//! owner. The Job's active counter alone is insufficient. Termination helpers
//! have separate owned Jobs and bounded cleanup; their startup does not postpone
//! the request's grace deadline. Unix confirmation distinguishes living tasks
//! from exited/zombie states. Restricted or incompatible Linux procfs views fail
//! confirmation instead of treating an incomplete scan as an empty group.
//! Lifecycle regressions live in `tests/plugin.rs`; `tests/host.rs` covers public
//! ownership/capacity, and `tests/unit/executor/host.rs` controls the separate call
//! settlement and resource-release barriers.
mod executor;
mod plugin;
mod streaming;
pub use executor::{
    LocalSubprocessExecutor, LocalSubprocessHost, LocalSubprocessHostConfig,
    LocalSubprocessHostObserver, LocalSubprocessHostPhase, LocalSubprocessHostSnapshot,
    LocalSubprocessRangePhase, LocalSubprocessRangeSnapshot, LocalSubprocessShutdownError,
    LocalSubprocessShutdownReport,
};
pub use plugin::LocalSubprocessExecutorPlugin;
pub use streaming::LocalStreamingProcessLauncher;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
