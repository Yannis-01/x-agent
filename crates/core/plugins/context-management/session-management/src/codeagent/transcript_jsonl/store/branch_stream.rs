//! branch 形态转录的流式读取：按分支指针从祖先到自身串联各级文件流，逐级过滤分支指针、
//! 非自身的 init 与父修订边界，不把各级记录一次性载入内存。旧格式父文件回退到既有加载缓存
//! 以保持与 `read_events` 基线一致。

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use context_management_contracts::transcript::transcript::{
    BoxEntryStream, EntryRecord, ReadChunk, ReadStreamParams, Revision, TranscriptError,
};
use context_management_contracts::transcript::{empty_entry_stream, error_entry_stream};
use core_contracts::SessionId;
use futures_util::StreamExt;

use super::super::format::{FORMAT_VERSION, RecordKind};
use super::super::stream::{self, probe_head};
use super::JsonlStore;
use super::branch::{MAX_BRANCH_DEPTH, is_init_entry};

struct Level {
    session_id: SessionId,
    path: PathBuf,
    own_level: bool,
    bound: Option<Revision>,
    /// 文件本身是现代格式，可直接用流式读取；旧格式父文件回退到加载缓存以保持基线语义。
    modern_format: bool,
}

impl JsonlStore {
    /// 为 branch 转录构造流：祖先 → 自身逐级串联；调用方保证参数是默认全量正向读取。
    pub(super) async fn branch_entry_stream(
        self: Arc<Self>,
        root_session: SessionId,
        root_path: PathBuf,
        params: ReadStreamParams,
        chunk: ReadChunk,
    ) -> BoxEntryStream<'static> {
        let mut levels = match self.resolve_branch_levels(&root_session, &root_path).await {
            Ok(levels) => levels,
            Err(error) => return error_entry_stream(error),
        };
        if levels.is_empty() {
            return empty_entry_stream();
        }
        levels.reverse();
        let streams = self.build_level_streams(levels, params, chunk).await;
        chain_level_streams(streams)
    }

    async fn resolve_branch_levels(
        &self,
        root_session: &SessionId,
        root_path: &PathBuf,
    ) -> Result<Vec<Level>, TranscriptError> {
        let mut levels = vec![Level {
            session_id: root_session.clone(),
            path: root_path.clone(),
            own_level: true,
            bound: None,
            modern_format: true,
        }];
        let mut visited = HashSet::from([root_session.clone()]);
        let root_head = match probe_head(root_path, root_session)? {
            Some(head) => head,
            None => return Ok(Vec::new()),
        };
        let mut pending_branch = root_head.branch;
        let mut bound: Option<Revision> = None;
        while let Some(branch) = pending_branch.take() {
            if levels.len() > MAX_BRANCH_DEPTH {
                agent_telemetry::event!(
                    Warn,
                    "branch stream chain exceeds the supported depth; truncating",
                    session_id = root_session.as_str(),
                );
                tracing::warn!(
                    target: super::LOG_TARGET,
                    session_id = root_session.as_str(),
                    depth = levels.len(),
                    "branch stream chain exceeds the supported depth; truncating"
                );
                break;
            }
            let parent = SessionId::new(branch.parent_session_id.clone());
            if !visited.insert(parent.clone()) {
                agent_telemetry::event!(
                    Warn,
                    "branch stream cycle detected; truncating",
                    session_id = root_session.as_str(),
                );
                tracing::warn!(
                    target: super::LOG_TARGET,
                    session_id = root_session.as_str(),
                    parent_session_id = parent.as_str(),
                    "branch stream cycle detected; truncating"
                );
                break;
            }
            bound = Some(bound.map_or(branch.parent_revision, |current| {
                current.min(branch.parent_revision)
            }));
            let Some(parent_path) = self.locate_session_for_read(&parent).await else {
                break;
            };
            match probe_head(&parent_path, &parent) {
                Ok(Some(parent_head)) => {
                    let modern_format = parent_head.format == Some(FORMAT_VERSION);
                    levels.push(Level {
                        session_id: parent,
                        path: parent_path,
                        own_level: false,
                        bound,
                        modern_format,
                    });
                    // 非现代格式层由加载缓存回退读取，但仍继续沿分支指针上溯祖先。
                    pending_branch = parent_head.branch;
                }
                Ok(None) => {
                    levels.push(Level {
                        session_id: parent,
                        path: parent_path,
                        own_level: false,
                        bound,
                        modern_format: false,
                    });
                }
                Err(error) => {
                    agent_telemetry::event!(
                        Warn,
                        "branch stream parent probe failed; using baseline loader",
                        session_id = root_session.as_str(),
                    );
                    tracing::warn!(
                        target: super::LOG_TARGET,
                        session_id = root_session.as_str(),
                        parent_session_id = parent.as_str(),
                        "error.type" = crate::diagnostics::transcript_error_type(&error),
                        "branch stream parent probe failed; using baseline loader"
                    );
                    let loaded = self.cache.load(&parent_path).await;
                    pending_branch = loaded.branch().cloned();
                    levels.push(Level {
                        session_id: parent,
                        path: parent_path,
                        own_level: false,
                        bound,
                        modern_format: false,
                    });
                }
            }
        }
        Ok(levels)
    }

    async fn build_level_streams(
        &self,
        levels: Vec<Level>,
        params: ReadStreamParams,
        chunk: ReadChunk,
    ) -> VecDeque<LevelStream> {
        let mut streams = VecDeque::with_capacity(levels.len());
        for level in levels {
            let stream = if level.modern_format {
                stream::spawn(level.path, level.session_id, params.clone(), chunk, false)
            } else {
                let loaded = self.cache.load(&level.path).await;
                let records: Vec<EntryRecord> = loaded
                    .records
                    .iter()
                    .filter(|record| keep_record(record, level.own_level, level.bound))
                    .cloned()
                    .collect();
                if records.is_empty() {
                    empty_entry_stream()
                } else {
                    Box::pin(futures_util::stream::once(async move { Ok(records) }))
                }
            };
            streams.push_back(LevelStream {
                stream,
                own_level: level.own_level,
                bound: level.bound,
            });
        }
        streams
    }
}

fn chain_level_streams(streams: VecDeque<LevelStream>) -> BoxEntryStream<'static> {
    Box::pin(futures_util::stream::unfold(
        (streams, false),
        move |(mut streams, failed)| async move {
            if failed {
                return None;
            }
            loop {
                let Some(level) = streams.front_mut() else {
                    return None;
                };
                let own_level = level.own_level;
                let bound = level.bound;
                match level.stream.next().await {
                    None => {
                        streams.pop_front();
                    }
                    Some(Err(error)) => {
                        return Some((Err(error), (streams, true)));
                    }
                    Some(Ok(batch)) => {
                        let records: Vec<EntryRecord> = batch
                            .into_iter()
                            .filter(|record| keep_record(record, own_level, bound))
                            .collect();
                        if !records.is_empty() {
                            return Some((Ok(records), (streams, false)));
                        }
                    }
                }
            }
        },
    ))
}

struct LevelStream {
    stream: BoxEntryStream<'static>,
    own_level: bool,
    bound: Option<Revision>,
}

fn keep_record(record: &EntryRecord, own_level: bool, bound: Option<Revision>) -> bool {
    if let Some(bound) = bound
        && record.revision >= bound
    {
        return false;
    }
    match super::super::format::record_kind(&record.entry) {
        Some(RecordKind::Branch) => false,
        Some(RecordKind::Metadata) if !own_level => !is_init_entry(&record.entry),
        _ => true,
    }
}
