//! Loop 本地扩展和宿主 Waterfall 扩展点。

mod continuation_waterfall;
mod lifecycle_waterfall;
mod loop_extension;
mod phase_waterfall;
mod prompt_waterfall;

pub use loop_extension::{HookFuture, LoopExtension};
