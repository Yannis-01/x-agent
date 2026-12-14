//! The entry contract of the general-purpose command sandbox.
//!
//! A caller describes one command and the restrictions it must run under
//! ([`SandboxRunRequest`]). The sandbox picks an implementation, reports what
//! it can and cannot enforce ([`SandboxAssessment`]) and, once the caller
//! decides, runs the command. Nothing here knows where a restriction came
//! from: that is the caller's business.

mod assessment;
mod capability;
mod outcome;
mod request;
mod service;

pub use assessment::*;
pub use capability::*;
pub use outcome::*;
pub use request::*;
pub use service::*;