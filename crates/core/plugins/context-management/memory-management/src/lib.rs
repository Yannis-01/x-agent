//! CodeAgent Memory/Retrieval 插件和上下文候选接口。

mod plugin;
pub use plugin::{MemoryPluginError, MemoryService, SqliteMemoryPlugin, publish_memory};

mod retrieval;
pub use retrieval::MemoryRetrieval;

mod sqlite;

pub use sqlite::{MemoryCandidate, MemoryError, MemorySearchLimits, MemoryWrite, SqliteMemory};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryDocument {
    pub id: String,
    pub text: String,
    pub source: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryHit {
    pub id: String,
    pub source: String,
    pub score: usize,
}

#[derive(Default)]
/// 供已有调用方使用的临时索引，持久检索使用 [`SqliteMemory`]。
pub struct MemoryIndex {
    documents: Vec<MemoryDocument>,
}

impl MemoryIndex {
    /// 添加文档时按 id 覆盖，避免同一事实在内存索引中重复。
    pub fn upsert(&mut self, document: MemoryDocument) {
        if let Some(existing) = self
            .documents
            .iter_mut()
            .find(|item| item.id == document.id)
        {
            *existing = document;
        } else {
            self.documents.push(document);
        }
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<MemoryHit> {
        let terms: Vec<String> = query
            .split_whitespace()
            .map(|term| term.to_lowercase())
            .filter(|term| !term.is_empty())
            .collect();
        let mut hits: Vec<_> = self
            .documents
            .iter()
            .filter_map(|document| {
                let text = document.text.to_lowercase();
                let score = terms
                    .iter()
                    .filter(|term| text.contains(term.as_str()))
                    .count();
                (score > 0).then(|| MemoryHit {
                    id: document.id.clone(),
                    source: document.source.clone(),
                    score,
                })
            })
            .collect();
        hits.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| left.id.cmp(&right.id))
        });
        hits.truncate(limit);
        hits
    }
}

#[cfg(test)]
#[path = "../tests/unit/tests.rs"]
mod tests;

mod descriptor;
pub use descriptor::{DESCRIPTOR, PLUGIN_ID};
pub use plugin::{Activation, Factory};
