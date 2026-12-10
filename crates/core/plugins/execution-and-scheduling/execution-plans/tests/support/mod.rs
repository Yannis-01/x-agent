//! goal 测试的共享辅助：样例目标，以及后续任务加入的契约层假服务。
//!
//! 本目录不放 `#[test]`。每个测试入口用自己的 `#[path]` 引入本模块，因此这里的再导出在单个
//! 测试目标里可能没有使用者；未用到的辅助同样只在部分目标里被引用。这些不是生产代码，
//! 对未使用项统一放行。

#![allow(dead_code, unused_imports)]

#[path = "sample.rs"]
mod sample;
pub use sample::*;
