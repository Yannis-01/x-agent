//! Per-turn relevant-memory prefetch, desc-only budgets and attachment injection.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use context_management_contracts::{
    CancellationToken, SessionId,
    memory::{
        AgentMemoryScope, FindRelevantMemoriesOptions, MemoryAttachment, MemoryDeletePayload,
        MemoryFirstRecallPayload, MemoryHeader, MemoryRecallPayload, RelevantMemory,
        SurfacedMemories,
    },
    session::{AttachmentMessage, AttachmentMessageExt, Message, MessageBlock, MessageExt},
};
use tokio::sync::oneshot;

use crate::memory_workspace::{
    MemoryWorkspace,
    detect::path_key,
    instructions::{
        ATTACHMENT_INSTRUCTIONS, discover_instruction_files_scoped, instruction_attachment,
    },
};

/// Maximum relevant memories considered per round.
pub const MAX_RELEVANT_MEMORIES: usize = 5;
/// desc-only character budget (about 1600 tokens).
pub const MEMORY_CHAR_BUDGET: usize = 6_400;
/// Session cumulative injected byte budget (60 KiB).
pub const MAX_SESSION_BYTES: u64 = 61_440;
/// Attachment subtype for relevant memory index lines.
pub const ATTACHMENT_RELEVANT_MEMORIES: &str = "relevant_memories";
/// Attachment subtype for nested memory references.
pub const ATTACHMENT_NESTED_MEMORY: &str = "nested_memory";
/// Attachment subtype for conditional rule injection.
pub const ATTACHMENT_CONDITIONAL_RULES: &str = "conditional_rules";

/// Event emission port.
pub trait MemoryEventEmitter: Send + Sync {
    /// Emit `memory-management/memory.delete`.
    fn emit_delete(&self, payload: MemoryDeletePayload);
    /// Emit `memory-management/memory.recall`.
    fn emit_recall(&self, payload: MemoryRecallPayload);
    /// Emit `memory-management/memory.search.first_recall`.
    fn emit_first_recall(&self, payload: MemoryFirstRecallPayload);
}

/// No-op emitter used by direct service construction.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopMemoryEventEmitter;

impl MemoryEventEmitter for NoopMemoryEventEmitter {
    fn emit_delete(&self, _: MemoryDeletePayload) {}
    fn emit_recall(&self, _: MemoryRecallPayload) {}
    fn emit_first_recall(&self, _: MemoryFirstRecallPayload) {}
}

pub(crate) struct PendingPrefetch {
    receiver: oneshot::Receiver<Vec<MemoryAttachment>>,
    cancel: CancellationToken,
}

/// Agent memory scope bound to a running session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AgentMemoryBinding {
    pub(crate) agent_type: String,
    pub(crate) scope: AgentMemoryScope,
}

#[derive(Default)]
pub(crate) struct RecallState {
    surfaced: Mutex<HashMap<SessionId, SurfacedMemories>>,
    prefetch: Mutex<HashMap<SessionId, PendingPrefetch>>,
    conditional_surfaced: Mutex<HashMap<SessionId, HashSet<String>>>,
    instructions_surfaced: Mutex<HashSet<SessionId>>,
    pub(crate) agent_memory: Mutex<HashMap<SessionId, AgentMemoryBinding>>,
    iteration: AtomicU64,
    first_recall_emitted: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn is_cjk(character: char) -> bool {
    matches!(
        character as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F
    )
}

fn input_length_ok(query: &str) -> bool {
    let cjk_count = query.chars().filter(|character| is_cjk(*character)).count();
    if cjk_count >= 2_usize {
        return true;
    }
    let mut run = 0_usize;
    let mut longest = 0_usize;
    for character in query.chars() {
        if character.is_ascii_alphanumeric() {
            run += 1_usize;
            longest = longest.max(run);
        } else {
            run = 0_usize;
        }
    }
    longest >= 3_usize
}

fn collect_paths(value: &serde_json::Value, output: &mut HashSet<String>) {
    if let Some(object) = value.as_object() {
        for key in ["file_path", "path", "filePath"] {
            if let Some(path) = object.get(key).and_then(serde_json::Value::as_str)
                && !path.trim().is_empty()
            {
                output.insert(path_key(Path::new(path.trim())));
            }
        }
    }
}

const MIN_PATH_TOKEN_LEN: usize = 3_usize;

fn is_path_char(character: char) -> bool {
    character.is_ascii_alphanumeric()
        || matches!(character, '_' | '-' | '.' | '/' | '\\' | '~' | ':')
}

fn trim_path_token(token: &str) -> &str {
    let trimmed = token.trim_matches(|character: char| {
        matches!(
            character,
            '"' | '\'' | '`' | ',' | ';' | ':' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'
        )
    });
    trimmed.trim_end_matches('.')
}

fn is_path_candidate(token: &str) -> bool {
    token.len() >= MIN_PATH_TOKEN_LEN
        && (token.contains('/') || token.contains('\\') || token.contains('.'))
}

fn extract_path_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut start: Option<usize> = None;
    for (index, character) in text
        .char_indices()
        .chain(std::iter::once((text.len(), ' ')))
    {
        if is_path_char(character) {
            if start.is_none() {
                start = Some(index);
            }
            continue;
        }
        let Some(begin) = start.take() else {
            continue;
        };
        let token = trim_path_token(&text[begin..index]);
        if is_path_candidate(token) && !tokens.iter().any(|existing| existing == token) {
            tokens.push(token.to_owned());
        }
    }
    tokens
}

pub(crate) fn read_file_paths(messages: &[Message]) -> HashSet<String> {
    let mut paths = HashSet::new();
    for message in messages {
        let is_user_message = matches!(message, Message::User(_));
        for block in message.blocks() {
            match block {
                MessageBlock::ToolUse { input, .. } => collect_paths(input, &mut paths),
                MessageBlock::ToolResult { content, .. } => collect_paths(content, &mut paths),
                MessageBlock::Text { text } if is_user_message => {
                    for token in extract_path_tokens(text) {
                        paths.insert(path_key(Path::new(&token)));
                    }
                }
                _ => {}
            }
        }
    }
    paths
}

/// Collect context paths mentioned in messages and the user query.
pub(crate) fn context_paths_from_turn(query: &str, messages: &[Message]) -> Vec<String> {
    let mut paths: Vec<String> = read_file_paths(messages).into_iter().collect();
    let mut seen: HashSet<String> = paths.iter().map(|path| path_key(Path::new(path))).collect();
    for token in extract_path_tokens(query) {
        if seen.insert(path_key(Path::new(&token))) {
            paths.push(token);
        }
    }
    paths
}

fn desc_line(path: &str, description: &str) -> String {
    let description = description.trim();
    if description.is_empty() {
        format!("- {path}")
    } else {
        format!("- [{description}]({path})")
    }
}

fn header_for(hit: &RelevantMemory) -> MemoryHeader {
    let filename = Path::new(&hit.path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned();
    MemoryHeader {
        filename,
        mtime_ms: hit.mtime_ms,
        description: hit.description.clone(),
        r#type: None,
        recall_count: 0,
        last_accessed_at_ms: 0,
    }
}

fn nested_references(path: &Path) -> Vec<PathBuf> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Some(parent) = path.parent() else {
        return Vec::new();
    };
    let mut references = Vec::new();
    let mut seen = HashSet::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(target) = trimmed
            .strip_prefix("@include external ")
            .or_else(|| trimmed.strip_prefix("@include "))
        {
            let target = target.trim();
            if target.to_ascii_lowercase().ends_with(".md") {
                let candidate = parent.join(target);
                if candidate.is_file() && seen.insert(path_key(&candidate)) {
                    references.push(candidate);
                }
            }
        }
        let mut rest = line;
        while let Some(start) = rest.find("](") {
            rest = &rest[start + 2..];
            let Some(end) = rest.find(')') else {
                break;
            };
            let target = rest[..end].trim();
            rest = &rest[end + 1..];
            if target.starts_with("http://")
                || target.starts_with("https://")
                || !target.to_ascii_lowercase().ends_with(".md")
            {
                continue;
            }
            let candidate = parent.join(target);
            if candidate.is_file() && seen.insert(path_key(&candidate)) {
                references.push(candidate);
            }
        }
    }
    references
}

fn description_for_nested(path: &Path) -> String {
    let Ok(content) = fs::read_to_string(path) else {
        return String::new();
    };
    crate::memory_workspace::frontmatter::parse_frontmatter(&content)
        .map(|frontmatter| frontmatter.description)
        .unwrap_or_default()
}

fn build_attachments(
    hits: &[RelevantMemory],
    already_surfaced: &HashSet<String>,
    read_paths: &HashSet<String>,
) -> Vec<MemoryAttachment> {
    let mut used_chars = 0_usize;
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut attachments = Vec::new();
    let mut selected_paths: Vec<PathBuf> = Vec::new();
    for hit in hits.iter().take(MAX_RELEVANT_MEMORIES) {
        if hit.path.trim().is_empty() {
            continue;
        }
        let key = path_key(Path::new(&hit.path));
        if already_surfaced.contains(&hit.path)
            || read_paths.contains(&key)
            || !seen_keys.insert(key)
        {
            continue;
        }
        let line = desc_line(&hit.path, &hit.description);
        let cost = line.chars().count().saturating_add(1);
        if used_chars.saturating_add(cost) > MEMORY_CHAR_BUDGET {
            break;
        }
        used_chars += cost;
        selected_paths.push(PathBuf::from(&hit.path));
        attachments.push(MemoryAttachment {
            r#type: ATTACHMENT_RELEVANT_MEMORIES.into(),
            source: hit.path.clone(),
            content: line,
            header: Some(header_for(hit)),
        });
    }
    for selected in selected_paths {
        for nested in nested_references(&selected) {
            let key = path_key(&nested);
            if already_surfaced.contains(&nested.to_string_lossy().into_owned())
                || read_paths.contains(&key)
                || !seen_keys.insert(key)
            {
                continue;
            }
            let source = nested.to_string_lossy().into_owned();
            let description = description_for_nested(&nested);
            let line = desc_line(&source, &description);
            let cost = line.chars().count().saturating_add(1);
            if used_chars.saturating_add(cost) > MEMORY_CHAR_BUDGET {
                break;
            }
            used_chars += cost;
            attachments.push(MemoryAttachment {
                r#type: ATTACHMENT_NESTED_MEMORY.into(),
                source,
                content: line,
                header: None,
            });
        }
    }
    attachments
}

fn first_recall_target(
    memory_dir: &Path,
    config: &crate::memory_workspace::MemoryWorkspaceConfig,
) -> Option<PathBuf> {
    for base in [memory_dir, config.memory_base().as_path()] {
        let contextfs = base.join("contextfs");
        if contextfs.join("memories").is_dir()
            && !contextfs.join("memories/.migrated-to-legacy").exists()
            && !contextfs.join(".migrated-to-legacy").exists()
        {
            return Some(base.to_path_buf());
        }
    }
    None
}

fn agent_memory_dir_for_config(
    config: &crate::memory_workspace::MemoryWorkspaceConfig,
    binding: &AgentMemoryBinding,
    directory: &str,
) -> Option<PathBuf> {
    let agents_config = crate::memory_agents::MemoryAgentsConfig {
        home_dir: Some(config.home_dir()),
        memory_base: Some(config.memory_base()),
        remote_memory_base: config.remote_memory_base,
        auto_memory_enabled: config.auto_memory_enabled(),
        include_external: false,
    };
    crate::memory_agents::path::resolve_memory_dir(
        &agents_config,
        &binding.agent_type,
        binding.scope,
        directory,
    )
    .ok()
}

impl MemoryWorkspace {
    /// Bind a session to its agent memory scope.
    pub fn record_agent_memory(
        &self,
        session_id: &SessionId,
        agent_type: &str,
        scope: AgentMemoryScope,
    ) {
        let trimmed = agent_type.trim();
        if trimmed.is_empty() {
            return;
        }
        lock(&self.recall.agent_memory).insert(
            session_id.clone(),
            AgentMemoryBinding {
                agent_type: trimmed.to_owned(),
                scope,
            },
        );
    }

    /// Drop the agent memory binding of a session.
    pub fn forget_agent_memory(&self, session_id: &SessionId) {
        lock(&self.recall.agent_memory).remove(session_id);
    }

    /// Directories searched for relevant memory: agent scope first, auto memory fallback.
    fn recall_directories(
        &self,
        session_id: &SessionId,
        config: &crate::memory_workspace::MemoryWorkspaceConfig,
        directory: &str,
    ) -> Option<(PathBuf, Option<PathBuf>)> {
        let binding = lock(&self.recall.agent_memory).get(session_id).cloned();
        let auto = config.auto_memory_dir(directory);
        if let Some(binding) = binding
            && let Some(agent_dir) = agent_memory_dir_for_config(config, &binding, directory)
            && agent_dir.is_dir()
        {
            let fallback = auto.is_dir().then_some(auto);
            return Some((agent_dir, fallback));
        }
        auto.is_dir().then_some((auto, None))
    }

    /// Start a non-blocking relevant-memory prefetch for a user turn.
    pub fn start_relevant_memory_prefetch(
        &self,
        session_id: &SessionId,
        directory: &str,
        query: &str,
        messages: &[Message],
        cancellation: CancellationToken,
    ) -> bool {
        let config = self.effective_config_for_directory(directory);
        if cancellation.is_cancelled()
            || !config.auto_memory_enabled()
            || !config.settings.memory_layer_filter
            || !input_length_ok(query)
        {
            return false;
        }
        let already_surfaced = {
            let surfaced = lock(&self.recall.surfaced);
            match surfaced.get(session_id) {
                Some(entry) if entry.total_bytes >= MAX_SESSION_BYTES => return false,
                Some(entry) => entry.paths.clone(),
                None => HashSet::new(),
            }
        };
        let Some(index) = self.index.clone() else {
            return false;
        };
        let Some((memory_dir, fallback_dir)) =
            self.recall_directories(session_id, &config, directory)
        else {
            return false;
        };
        let read_paths = read_file_paths(messages);
        let already_for_build = already_surfaced.clone();
        let child = CancellationToken::new();
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = lock(&self.recall.prefetch);
            if let Some(previous) = pending.insert(
                session_id.clone(),
                PendingPrefetch {
                    receiver,
                    cancel: child.clone(),
                },
            ) {
                previous.cancel.cancel();
            }
        }
        let query = query.to_owned();
        let memory_dir = memory_dir.to_string_lossy().into_owned();
        let fallback_dir = fallback_dir.map(|path| path.to_string_lossy().into_owned());
        let chain_id = format!(
            "memory-{}",
            self.recall.iteration.fetch_add(1, Ordering::SeqCst) + 1_u64
        );
        let child_for_index = child.clone();
        let child_for_select = child.clone();
        let cancel_watch = cancellation.clone();
        let child_for_watch = child.clone();
        tokio::spawn(async move {
            let watcher = tokio::spawn(async move {
                cancel_watch.cancelled().await;
                child_for_watch.cancel();
            });
            let opts = FindRelevantMemoriesOptions {
                cancel_signal: Some(child_for_index),
                already_surfaced,
                query_chain_id: Some(chain_id),
                exclude_types: HashSet::from(["persistent".to_owned()]),
            };
            let fallback_opts = opts.clone();
            let join = tokio::task::spawn_blocking(move || {
                let primary = index.find_relevant(&query, &memory_dir, &opts);
                if primary.as_ref().is_ok_and(|hits| !hits.is_empty()) {
                    return primary;
                }
                match fallback_dir {
                    Some(fallback) => index.find_relevant(&query, &fallback, &fallback_opts),
                    None => primary,
                }
            });
            let result = tokio::select! {
                _ = child_for_select.cancelled() => None,
                result = join => result.ok().and_then(Result::ok),
            };
            watcher.abort();
            if child_for_select.is_cancelled() {
                return;
            }
            if let Some(hits) = result {
                let attachments = build_attachments(&hits, &already_for_build, &read_paths);
                let _ = sender.send(attachments);
            }
        });
        true
    }

    /// Consume a ready prefetch result without blocking.
    pub fn take_ready_relevant_memories(
        &self,
        session_id: &SessionId,
        messages: &[Message],
    ) -> Vec<AttachmentMessage> {
        let read_paths = read_file_paths(messages);
        let ready = {
            let mut pending = lock(&self.recall.prefetch);
            let Some(entry) = pending.get_mut(session_id) else {
                return Vec::new();
            };
            match entry.receiver.try_recv() {
                Ok(attachments) => {
                    pending.remove(session_id);
                    Some(attachments)
                }
                Err(oneshot::error::TryRecvError::Empty) => None,
                Err(oneshot::error::TryRecvError::Closed) => {
                    pending.remove(session_id);
                    None
                }
            }
        };
        let Some(attachments) = ready else {
            return Vec::new();
        };
        let mut output = Vec::new();
        let mut first_base: Option<String> = None;
        {
            let mut surfaced = lock(&self.recall.surfaced);
            let entry = surfaced.entry(session_id.clone()).or_default();
            for attachment in attachments {
                if attachment.source.trim().is_empty() {
                    continue;
                }
                let key = path_key(Path::new(&attachment.source));
                if entry.paths.contains(&attachment.source) || read_paths.contains(&key) {
                    continue;
                }
                let length = u64::try_from(attachment.content.len()).unwrap_or(u64::MAX);
                if entry.total_bytes.saturating_add(length) > MAX_SESSION_BYTES {
                    continue;
                }
                entry.paths.insert(attachment.source.clone());
                entry.total_bytes = entry.total_bytes.saturating_add(length);
                if first_base.is_none()
                    && let Some(parent) = Path::new(&attachment.source).parent()
                {
                    first_base = Some(parent.to_string_lossy().into_owned());
                }
                let memory_dir = Path::new(&attachment.source)
                    .parent()
                    .map(|parent| parent.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let filename = Path::new(&attachment.source)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_owned();
                self.events.emit_recall(MemoryRecallPayload {
                    memory_dir,
                    filename,
                    source: "workspace".into(),
                });
                let message: AttachmentMessage =
                    AttachmentMessage::text(attachment.r#type, attachment.content)
                        .with_is_mute(true);
                output.push(message);
            }
        }
        if !output.is_empty()
            && let Some(base) = first_base
        {
            let base_path = PathBuf::from(&base);
            if let Some(target) = first_recall_target(&base_path, &self.config)
                && !self
                    .recall
                    .first_recall_emitted
                    .swap(true, Ordering::SeqCst)
            {
                self.events.emit_first_recall(MemoryFirstRecallPayload {
                    memory_dir: target.to_string_lossy().into_owned(),
                });
            }
        }
        output
    }

    /// Cancel a pending prefetch without clearing surfaced paths.
    pub fn cancel_pending_prefetch(&self, session_id: &SessionId) {
        if let Some(pending) = lock(&self.recall.prefetch).remove(session_id) {
            pending.cancel.cancel();
        }
    }

    /// Build conditional rule attachments matching context paths (deduplicated per session).
    pub fn conditional_rule_attachments(
        &self,
        session_id: &SessionId,
        directory: &str,
        context_paths: &[String],
    ) -> Vec<AttachmentMessage> {
        if context_paths.is_empty() {
            return Vec::new();
        }
        let mut matched = match self.rules.as_ref() {
            Some(rules) => rules
                .match_conditional_rules(directory, context_paths)
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let config = self.effective_config_for_directory(directory);
        let user_home = config
            .settings
            .user_settings_enabled
            .then(|| config.home_dir());
        matched.extend(crate::memory_rules::match_compat_conditional_rules(
            &config.project_root(directory),
            user_home.as_deref(),
            directory,
            context_paths,
        ));
        let mut surfaced = lock(&self.recall.conditional_surfaced);
        let seen = surfaced.entry(session_id.clone()).or_default();
        let mut attachments = Vec::new();
        for file in matched {
            let key = path_key(Path::new(&file.path));
            if !seen.insert(key) {
                continue;
            }
            let content = file.content.trim();
            if content.is_empty() {
                continue;
            }
            attachments.push(
                AttachmentMessage::text(ATTACHMENT_CONDITIONAL_RULES, content).with_is_mute(true),
            );
        }
        attachments
    }

    /// Collect conditional rules from a query and message list.
    pub fn collect_conditional_rule_attachments(
        &self,
        session_id: &SessionId,
        directory: &str,
        query: &str,
        messages: &[Message],
    ) -> Vec<AttachmentMessage> {
        let paths = context_paths_from_turn(query, messages);
        self.conditional_rule_attachments(session_id, directory, &paths)
    }

    /// Collect base instruction attachments for a directory (deduplicated per session).
    pub fn collect_instruction_attachments(
        &self,
        session_id: &SessionId,
        directory: &str,
    ) -> Vec<AttachmentMessage> {
        self.collect_instruction_attachments_scoped(session_id, directory, true)
    }

    /// Collect base instruction attachments, optionally excluding managed/user layers.
    pub(crate) fn collect_instruction_attachments_scoped(
        &self,
        session_id: &SessionId,
        directory: &str,
        include_global: bool,
    ) -> Vec<AttachmentMessage> {
        {
            let mut surfaced = lock(&self.recall.instructions_surfaced);
            if !surfaced.insert(session_id.clone()) {
                return Vec::new();
            }
        }
        let config = self.effective_config_for_directory(directory);
        let files = discover_instruction_files_scoped(&config, directory, include_global);
        files
            .iter()
            .filter_map(|file| instruction_attachment(ATTACHMENT_INSTRUCTIONS, file))
            .collect()
    }

    /// Mark the turn finished. An unsettled prefetch stays pending for the next
    /// collection point (AR-WS-RP02); ready results are consumed by collection.
    pub fn finish_turn(&self, _session_id: &SessionId) {
        // Intentionally keep the pending handle until the next collection point,
        // session close, explicit cancellation, or replacement by a new query.
    }

    /// Reset per-session surfacing state and pending work (session close / compact).
    pub fn reset_session(&self, session_id: &SessionId) {
        self.cancel_pending_prefetch(session_id);
        lock(&self.recall.surfaced).remove(session_id);
        lock(&self.recall.conditional_surfaced).remove(session_id);
        lock(&self.recall.instructions_surfaced).remove(session_id);
        lock(&self.recall.agent_memory).remove(session_id);
    }
}
