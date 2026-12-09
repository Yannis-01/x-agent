//! 分支基线的读侧拼接：branch 形态的会话只存自身增量，读取时先回放父会话基线。
//!
//! 文件头部的一行 `{"type":"branch","parentSessionId":…,"parentRevision":N}` 声明基线来源：
//! 读取该会话时先取父会话的解析结果、截取修订号小于 `N` 的记录，再拼上本会话自身记录。
//! 父会话本身也可能是 branch 形态，因此解析沿指针递归（最多 [`MAX_BRANCH_DEPTH`] 层，遇环即停）。
//!
//! 拼接时剔除每一层的版本头与分支指针（它们只用于定位文件）；**父会话的 init 条目同样剔除**——
//! init 记录会话身份（cwd、父会话、权限模式），保留父会话的 init 会让恢复过程把子会话认成父会话。
//! 父会话的内容与元数据记录保留：这是分支继承上下文的语义。

use std::collections::HashSet;

use context_management_contracts::transcript::transcript::{EntryRecord, EntryValue};
use core_contracts::SessionId;
use serde_json::Value;

use super::JsonlStore;
use crate::codeagent::transcript_jsonl::format::{RecordKind, record_kind};
use crate::codeagent::transcript_jsonl::load::LoadedTranscript;

/// 基线回溯的最大层数：防御畸形数据造成的长链或环。
pub(super) const MAX_BRANCH_DEPTH: usize = 32;

/// init 条目的 `message.subtype`。
const INIT_SUBTYPE: &str = "init";

impl JsonlStore {
    /// 把会话自身的记录与父会话基线拼成完整的记录序列（按修订升序）。
    pub(super) async fn resolve_branch_baseline(
        &self,
        session_id: &SessionId,
        loaded: &LoadedTranscript,
    ) -> Vec<EntryRecord> {
        // 自身文件的版本头：拼接结果必须以它打头（重放要求首条是版本头，父会话的头已剔除）。
        let own_header = loaded
            .records
            .first()
            .filter(|record| record_kind(&record.entry) == Some(RecordKind::Format))
            .cloned();
        // levels[0] 是自身文件；后续依次是父、祖父……；`cut` 是该层在子层修订空间里的边界。
        let mut levels: Vec<(Vec<EntryRecord>, Option<u64>)> = vec![(loaded.records.clone(), None)];
        let mut visited: HashSet<SessionId> = HashSet::from([session_id.clone()]);
        let mut head = loaded.branch().cloned();
        while let Some(current) = head {
            if levels.len() > MAX_BRANCH_DEPTH {
                tracing::warn!(
                    target: crate::codeagent::transcript_jsonl::store::LOG_TARGET,
                    session_id = session_id.as_str(),
                    depth = levels.len(),
                    "branch baseline chain exceeds the supported depth; truncating"
                );
                break;
            }
            let parent = SessionId::new(current.parent_session_id.clone());
            if !visited.insert(parent.clone()) {
                tracing::warn!(
                    target: crate::codeagent::transcript_jsonl::store::LOG_TARGET,
                    session_id = session_id.as_str(),
                    parent_session_id = parent.as_str(),
                    "branch baseline cycle detected; truncating"
                );
                break;
            }
            let Some(file) = self.locate_session_for_read(&parent).await else {
                break;
            };
            let parent_loaded = self.cache.load(&file).await;
            head = parent_loaded.branch().cloned();
            levels.push((parent_loaded.records.clone(), Some(current.parent_revision)));
        }
        // 从最外层祖先拼到自身；每层剔除版本头、分支指针与非自身的 init 条目，再按子层的边界截断。
        let mut resolved: Vec<EntryRecord> = Vec::new();
        for (index, (records, cut)) in levels.iter().enumerate().rev() {
            let own_level = index == 0;
            resolved.extend(
                records
                    .iter()
                    .filter(|record| keep_in_baseline(record, own_level))
                    .cloned(),
            );
            if let Some(cut) = *cut {
                resolved.retain(|record| record.revision < cut);
            }
        }
        // 基线被截断或父会话文件缺失时，首条可能不是版本头：补回自身的版本头。
        if resolved.first().map(|record| record_kind(&record.entry))
            != Some(Some(RecordKind::Format))
            && let Some(header) = own_header
        {
            resolved.insert(0, header);
        }
        resolved
    }
}

/// 单条记录是否进入拼接结果：版本头与分支指针永远剔除；非自身层剔除 init 条目。
fn keep_in_baseline(record: &EntryRecord, own_level: bool) -> bool {
    match record_kind(&record.entry) {
        Some(RecordKind::Format | RecordKind::Branch) => false,
        Some(RecordKind::Message) if !own_level => !is_init_entry(&record.entry),
        _ => true,
    }
}

/// 会话 init 条目：`isMeta=true` 且 `message.subtype == "init"`。
pub(super) fn is_init_entry(entry: &EntryValue) -> bool {
    entry
        .get("isMeta")
        .or_else(|| entry.get("is_meta"))
        .and_then(Value::as_bool)
        == Some(true)
        && entry
            .get("message")
            .and_then(|message| message.get("subtype"))
            .and_then(Value::as_str)
            == Some(INIT_SUBTYPE)
}
