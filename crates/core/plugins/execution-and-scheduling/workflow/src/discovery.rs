//! 脚本发现：按来源档位扫描目录，同名脚本由高优先级覆盖。
//!
//! 扫描顺序由调用方给出（低到高），同一档位内按文件名排序，保证多次调用结果
//! 一致。只接受 `.js`、单文件不超过 1 MiB、名称合法且通过静态合同校验的脚本；
//! 其余文件跳过并继续，不因一个坏文件丢失整个列表。
//!
//! 目录级缓存（mtime）与内容哈希缓存尚未实现：当前每次调用都重新读目录，等
//! 模板列表接口落地时再按设计补缓存。

use std::collections::BTreeMap;
use std::fs;

use workflow_contracts::{DiscoveryRoot, WorkflowScript, WorkflowSource};

use crate::workflow::contract::validate;

/// 单个脚本文件的大小上限：1 MiB。
pub const MAX_SCRIPT_BYTES: u64 = 1024 * 1024;

/// 脚本名称的最大字符数。
const NAME_MAX_CHARS: usize = 128;

/// 按给定顺序发现脚本；返回结果按名称排序。
///
/// `roots` 必须从低优先级到高优先级排列；同名脚本后发现的覆盖先发现的。
/// 目录不存在、不是目录或不可读时视为"无该来源"，不报错。
pub fn discover(roots: &[DiscoveryRoot]) -> Vec<WorkflowScript> {
    let mut found: BTreeMap<String, WorkflowScript> = BTreeMap::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(&root.directory) else {
            continue;
        };
        let mut files: Vec<_> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .collect();
        files.sort();
        for path in files {
            if path.extension().and_then(|extension| extension.to_str()) != Some("js") {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if !is_valid_name(name) {
                continue;
            }
            let Ok(metadata) = fs::metadata(&path) else {
                continue;
            };
            if !metadata.is_file() || metadata.len() > MAX_SCRIPT_BYTES {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(meta) = validate(&content) else {
                continue;
            };
            found.insert(
                name.to_owned(),
                WorkflowScript {
                    name: name.to_owned(),
                    source: root.source,
                    path,
                    meta: workflow_contracts::ScriptMeta {
                        name: meta.name,
                        description: meta.description,
                        phases: meta.phases,
                    },
                },
            );
        }
    }
    found.into_values().collect()
}

/// 脚本名称规则：1–128 个字符，只允许 ASCII 字母、数字、`-`、`_`、`:`。
///
/// 与技能/命令的资产命名规则一致，避免在大小写不敏感的文件系统上出现两个
/// 名称指向同一个文件。
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= NAME_MAX_CHARS
        && name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | ':')
        })
}

/// 全部来源的默认扫描顺序；方便装配方按需截取。
pub fn ordered_sources() -> &'static [WorkflowSource] {
    &WorkflowSource::ALL
}
