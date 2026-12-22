//! `session` 插件的代理式会话检索（AR-SE-16~18）：候选预过滤、转录摘录与可插拔的语义排序。
//!
//! `SessionApi` 的实现块只有一处（`session.rs`），那里把 `agentic_session_search` 转发到本模块的
//! 固有方法 `Session::agentic_session_search`。检索分两步：先按标题、tag、首条 prompt 与转录摘录
//! 做大小写不敏感的包含匹配（[`prefilter`]：命中项在前，未命中项补位至
//! [`MAX_SESSIONS_TO_SEARCH`]），再交给注入的 [`SearchRanker`]（小模型适配器）按语义相关性排序。
//! 排序器经 [`Session::with_ranker`] 注入；没有注入时检索降级（D10）：返回空列表并记 warn，
//! 不阻塞列表展示。

use context_management_contracts::BoxFuture;
use context_management_contracts::session::MessageExt;
use context_management_contracts::session::{MessageBlock, SessionError, SessionLogEntry};
use context_management_contracts::transcript::{EntryValue, ReadParams, TranscriptTarget};
use core_contracts::{CancellationToken, SessionId};
use serde_json::Value;

use super::codec::{Projected, project};
use super::queries::META_TAG;
use super::replay::{ReplayOptions, replay_view};
use super::session::Session;

/// 日志 target。
const LOG_TARGET: &str = "codeagent_session";

/// 一次检索交给排序器的候选上限：命中项不足时用未命中项补位到此数。
pub const MAX_SESSIONS_TO_SEARCH: usize = 100;

/// 每个候选的转录摘录的字符上限。
pub const MAX_TRANSCRIPT_CHARS: usize = 2000;

/// 参与排序的一个候选：调用方给的日志条目，加上为检索读出的 tag 与转录摘录。
#[derive(Clone, Debug)]
pub struct SearchCandidate {
    /// 调用方给的会话日志条目。
    pub log: SessionLogEntry,
    /// 会话元数据里的 `tag`；没有或读取失败时为 `None`。
    pub tag: Option<String>,
    /// 转录摘录（[`excerpt_from_entries`]）；读不到转录时为空。
    pub excerpt: String,
}

/// 语义排序器：按检索词对候选排序，返回候选在 `candidates` 里的下标，按相关性从高到低。
/// 契约没有小模型 sideQuery，排序器由适配器注入；它失败只让本次检索降级为空列表。
pub trait SearchRanker: Send + Sync {
    /// 返回候选的下标，按相关性从高到低。
    fn rank<'a>(
        &'a self,
        query: &'a str,
        candidates: &'a [SearchCandidate],
    ) -> BoxFuture<'a, Result<Vec<usize>, String>>;
}

/// 没有排序器时的占位实现：恒返回 `Err("no search ranker configured")`。
pub struct NoRanker;

impl SearchRanker for NoRanker {
    fn rank<'a>(
        &'a self,
        _query: &'a str,
        _candidates: &'a [SearchCandidate],
    ) -> BoxFuture<'a, Result<Vec<usize>, String>> {
        Box::pin(async move { Err("no search ranker configured".to_owned()) })
    }
}

/// 预过滤（AR-SE-16）：标题、tag、首条 prompt、转录摘录任一字段大小写不敏感地包含 `query` 的
/// 候选是命中项，按原序排在前；未命中项按原序补位，总计至多 [`MAX_SESSIONS_TO_SEARCH`] 条。
/// 输入顺序即调用方的列表顺序（最近的在前），补位因此取到的是最近的未命中项。
pub fn prefilter(query: &str, candidates: Vec<SearchCandidate>) -> Vec<SearchCandidate> {
    let query = query.to_lowercase();
    let (mut hits, misses): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|candidate| candidate.matches(&query));
    hits.extend(misses);
    hits.truncate(MAX_SESSIONS_TO_SEARCH);
    hits
}

impl SearchCandidate {
    /// 关键词（已转小写）是否出现在标题、tag、首条 prompt 或转录摘录里。
    fn matches(&self, query: &str) -> bool {
        contains_ignoring_case(self.log.title.as_deref(), query)
            || contains_ignoring_case(self.tag.as_deref(), query)
            || contains_ignoring_case(self.log.first_prompt.as_deref(), query)
            || contains_ignoring_case(Some(&self.excerpt), query)
    }
}

/// 转录摘录（AR-SE-18）：按转录顺序拼接各投影消息的文本块，以 `\n` 分隔；超过
/// [`MAX_TRANSCRIPT_CHARS`] 个字符时在字符边界截断并追加 `…`。init 条目、边界等不投影为消息的
/// 条目，以及空文本块，都不参与。
pub fn excerpt_from_entries(entries: &[EntryValue]) -> String {
    let mut excerpt = String::new();
    let mut remaining = MAX_TRANSCRIPT_CHARS;
    let mut truncated = false;
    for text in text_blocks(entries) {
        // 分隔符与文本都占字符额度；放不下即为截断，余下的条目不再投影。
        if (!excerpt.is_empty() && push_bounded(&mut excerpt, &mut remaining, "\n"))
            || push_bounded(&mut excerpt, &mut remaining, &text)
        {
            truncated = true;
            break;
        }
    }
    if truncated {
        excerpt.push('…');
    }
    excerpt
}

impl Session {
    /// 代理式会话检索（AR-SE-16~18）：
    ///
    /// 1. `query` 去掉首尾空白后为空，或 `logs` 为空 → `InvalidInput`。
    /// 2. 为每条日志读出 `tag`（元数据 `tag` 的字符串值）与转录摘录；读取失败只让该候选的
    ///    摘录为空 / tag 为 `None`，并记 warn。
    /// 3. `signal` 已取消 → 空列表，不再调用排序器。
    /// 4. [`prefilter`] 后交给排序器：没有排序器、排序器失败 → 空列表并记 warn。
    /// 5. 把排序器给的下标映射回日志条目；越界的下标忽略（记 warn），全部越界才是空列表。
    pub(super) async fn agentic_session_search(
        &self,
        query: &str,
        logs: &[SessionLogEntry],
        signal: Option<CancellationToken>,
    ) -> Result<Vec<SessionLogEntry>, SessionError> {
        let query = query.trim();
        if query.is_empty() {
            return Err(SessionError::InvalidInput("query must not be empty".into()));
        }
        if logs.is_empty() {
            return Err(SessionError::InvalidInput("logs must not be empty".into()));
        }
        let mut loaded = Vec::with_capacity(logs.len());
        for log in logs {
            loaded.push(SearchCandidate {
                tag: self.session_tag(&log.session_id).await,
                excerpt: self.transcript_excerpt(&log.session_id).await,
                log: log.clone(),
            });
        }
        if signal.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Ok(Vec::new());
        }
        let candidates = prefilter(query, loaded);
        let Some(ranker) = self.inner.ranker.get() else {
            agent_telemetry::event!(Warn, "session_search_ranker_missing");
            tracing::warn!(
                target: LOG_TARGET,
                query_chars = query.chars().count(),
                candidates = candidates.len(),
                "session_search_ranker_missing"
            );
            return Ok(Vec::new());
        };
        let indices = match ranker.rank(query, &candidates).await {
            Ok(indices) => indices,
            Err(error) => {
                agent_telemetry::event!(Warn, "session_search_ranker_failed");
                tracing::warn!(
                    target: LOG_TARGET,
                    query_chars = query.chars().count(),
                    error = %error,
                    "session_search_ranker_failed"
                );
                return Ok(Vec::new());
            }
        };
        let mut ranked = Vec::with_capacity(indices.len());
        let mut ignored = 0;
        for index in indices {
            match candidates.get(index) {
                Some(candidate) => ranked.push(candidate.log.clone()),
                None => ignored += 1,
            }
        }
        if ignored > 0 {
            agent_telemetry::event!(Warn, "session_search_ranker_index_out_of_range");
            tracing::warn!(
                target: LOG_TARGET,
                query_chars = query.chars().count(),
                ignored,
                candidates = candidates.len(),
                "session_search_ranker_index_out_of_range"
            );
        }
        Ok(ranked)
    }

    /// 会话的 tag：元数据 `tag` 的字符串值；没有 tag、值不是字符串或读取失败（记 warn）时为
    /// `None`。`tag` 由 session-archive 写入，因此从透明快照里按字段名取。
    async fn session_tag(&self, session_id: &SessionId) -> Option<String> {
        match self.inner.meta.api.get_session_metas(session_id).await {
            Ok(snapshot) => crate::codeagent::session_meta::flatten_by_name(snapshot)
                .get(META_TAG)
                .and_then(Value::as_str)
                .map(str::to_owned),
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "session_meta_read_failed",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    error = ?error,
                    "session_meta_read_failed"
                );
                None
            }
        }
    }

    /// 会话的转录摘录（当前链上可达的条目）；读取失败（含会话没有转录）视为空摘录并记 warn。
    ///
    /// 摘录是检索用的历史证据，固定沿压缩边界回溯：`showPreCompactMessages` 管的是消息展示与
    /// 恢复视图，不应让检索看不见压缩前的内容。
    async fn transcript_excerpt(&self, session_id: &SessionId) -> String {
        let params = ReadParams::default();
        match self
            .inner
            .transcript
            .api
            .read_events(&TranscriptTarget::Session(session_id.clone()), &params)
            .await
        {
            Ok(records) => {
                // 检索是历史证据，固定沿压缩边界回溯：取压缩前的全量视图。
                let records = replay_view(
                    &records,
                    &ReplayOptions {
                        keep_pre_compact: true,
                        ..ReplayOptions::default()
                    },
                );
                let entries: Vec<EntryValue> =
                    records.into_iter().map(|record| record.entry).collect();
                excerpt_from_entries(&entries)
            }
            Err(error) => {
                agent_telemetry::event!(
                    Warn,
                    "session_search_excerpt_unavailable",
                    session_id = session_id.as_str(),
                );
                tracing::warn!(
                    target: LOG_TARGET,
                    session_id = session_id.as_str(),
                    error = ?error,
                    "session_search_excerpt_unavailable"
                );
                String::new()
            }
        }
    }
}

/// 各投影消息的文本块，按转录顺序；init 条目、边界等不投影为消息的条目与空文本块不参与。
/// 惰性求值：摘录装满后余下的条目不再投影。
fn text_blocks(entries: &[EntryValue]) -> impl Iterator<Item = String> + '_ {
    entries
        .iter()
        .filter_map(|entry| match project(entry) {
            Projected::Message(message) => Some(message),
            Projected::Init(_) | Projected::Other => None,
        })
        .flat_map(|message| message.blocks().to_vec())
        .filter_map(|block| match block {
            MessageBlock::Text { text } => Some(text),
            _ => None,
        })
        .filter(|text| !text.is_empty())
}

/// 向 `excerpt` 追加 `piece`，最多 `remaining` 个字符（按字符计，截在字符边界上）并相应扣减
/// `remaining`；`piece` 放不下时丢弃余下部分并返回 `true`。
fn push_bounded(excerpt: &mut String, remaining: &mut usize, piece: &str) -> bool {
    match piece.char_indices().nth(*remaining) {
        Some((index, _)) => {
            excerpt.push_str(&piece[..index]);
            *remaining = 0;
            true
        }
        None => {
            excerpt.push_str(piece);
            *remaining -= piece.chars().count();
            false
        }
    }
}

/// `field` 是否大小写不敏感地包含 `query`（`query` 已转小写）；`field` 为 `None` 时为否。
fn contains_ignoring_case(field: Option<&str>, query: &str) -> bool {
    field.is_some_and(|field| field.to_lowercase().contains(query))
}

#[cfg(test)]
#[path = "../../../tests/unit/codeagent/session/search/tests.rs"]
mod tests;
