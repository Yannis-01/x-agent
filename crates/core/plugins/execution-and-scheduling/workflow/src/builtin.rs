//! 内置工作流：随插件发布、优先级最低的脚本。
//!
//! 内置脚本编译进二进制；发现时按旧实现的行为**物化**到系统临时目录，文件名取脚本
//! `meta.name`，因此运行器的读文件路径、产物路径与其他来源一致。同名脚本会被用户级
//! 或项目级覆盖。

use std::path::PathBuf;
use std::sync::OnceLock;

use crate::workflow::contract::validate;

/// 内置脚本原文；顺序不影响覆盖（同名由发现顺序决定）。
pub const SCRIPTS: [&str; 2] = [
    include_str!("builtin/large-refactor.js"),
    include_str!("builtin/deep-verification.js"),
];

/// 物化后的内置工作流目录；失败时为 `None`（只是少了这一档，不影响其他来源）。
pub fn materialize() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let hash = fnv1a(SCRIPTS.concat().as_bytes());
        let directory =
            std::env::temp_dir().join(format!("codeagent-bundled-workflows-{hash:016x}"));
        std::fs::create_dir_all(&directory).ok()?;
        for script in SCRIPTS {
            let meta = validate(script).ok()?;
            std::fs::write(directory.join(format!("{}.js", meta.name)), script).ok()?;
        }
        Some(directory)
    })
    .clone()
}

/// 32 位 FNV-1a，只用于给物化目录一个稳定且不冲突的名字。
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}
