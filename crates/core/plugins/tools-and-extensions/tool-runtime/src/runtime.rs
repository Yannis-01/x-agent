//! Generic Tool Runtime state. No tool-name, caller-role or parameter semantics.
//!
//! [`ToolRuntimeHost`] bounds real callbacks across Cordis provider generations.
//! [`crate::ToolRuntimeProviderPlugin`] publishes the existing shared Service.
//! Rewriting, validation, classification and invocation share one opaque prepared receipt;
//! the registry's lock orders actual admission against unregister and before
//! policy instances. Before/guards require all declared producers and aggregate
//! restrictions monotonically. Ask uses a separate single-claim typed waterfall
//! over registered owners; only its bound Allow continues through guards and
//! admission. Around wraps delegate and local execution; independent rewrite
//! callbacks pass whole values into validation and freezing. Output
//! policies run after the descriptor; execution feedback accepts generic
//! progress with independent channel throttling and a terminal best-effort flush.
//! The single input rewrite channel fails on unhandled errors. Optional fallback
//! is an explicit listener return, never a Runtime decision. Required exact
//! producer receipts must have actually completed and remain valid at dispatch.
//! Bodies return raw values or domain refusals. Each definition explicitly
//! materializes raw values with its synchronous descriptor before the existing
//! common outcome/freeze exit; Runtime never reads raw value fields.
//! Schema queries resolve and authorize on every request, then share a
//! data-only projection cache. The Service still validates/refilters fresh rows;
//! cached bytes never stand in for authority or a current registration lease.
//! Whole-artifact after producers use finite real effect ownership; optional
//! failures keep the previous artifact and required failures close settlement.
//! Execution and after data share one context collector, sealed with
//! the same final result; message roles and persistence stay with callers.
//! Explicit aliases resolve to the same canonical registration before access
//! checks. Model schemas remain canonical-only; original request names survive
//! preparation, execution and result correlation and are rechecked at admission.
//! Progress uses the same finite read-only notification owner, not effect slots.
//! Synchronous prefixes are owned before entry and atomically transfer to the
//! asynchronous-tail phase. Both remain in retirement drain; closing never
//! waits for a tool slot or changes the frozen outcome.
//! Accepted report counts/JSON bytes and complete-value tails do not interpret
//! domain streams; notification loss does not change the invocation result.
//! Diagnostics uses the formal observation writer supplied by trusted assembly.
//! Its closed facts carry no model data, source labels or error text. A call has
//! one explicit missing-parent root; actual stages are children and its frozen
//! outcome ends that same operation outside the result lock. Recording refusal
//! does not authorize or fail work. Export and query publication are independent.
pub(crate) mod after;
pub(crate) mod agent_policy;
pub(crate) mod checked;
mod context;
mod diagnostics;
pub(crate) mod event_envelope;
mod observation;
mod progress;
pub(crate) mod progress_publication;
mod registry;
pub use registry::LocalToolRegistry;
pub use registry::{DiscoveryError, DiscoveryReceipt, ToolPresentation};
mod owner;
mod schema;
mod schema_projection;
pub use agent_policy::AgentPolicyRegistry;
pub use owner::{ToolRuntimeHost, ToolRuntimeLimits};
pub(crate) mod ask;
pub(crate) mod before;
pub(crate) mod engine;
pub(crate) mod environment;
mod file_edit;
pub(crate) mod file_edit_publication;
pub(crate) mod rewrite;

/// 工具运行时诊断事件的统一日志 target；宿主按它把日志写入 Agent Runtime 的滚动文件。
pub const LOG_TARGET: &str = "codeagent_tool_runtime";

// Effective registry mutations publish best-effort readonly view invalidations;
// no listener runs on synchronous catalog stacks. A view reference persists
// through query/refilter while a remount mints a different private identity.

pub(crate) use engine::{approve_prepared, prepared_verdict};
