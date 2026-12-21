//! Internal markers and policy state for memory-owned extraction forks.
//!
//! Extraction prompts carry an internal marker so the memory plugin can
//! recognize its own `SilentFork` child sessions and distinguish them from
//! ordinary subagent sessions. The marker also carries the memory and
//! workspace directories used by the runtime tool gate.

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard},
};

use context_management_contracts::session::{Message, MessageBlock};

/// Prefix of the internal extraction marker.
pub const EXTRACTION_MARKER_PREFIX: &str = "<!-- codeagent-memory-extraction:v1";

/// Kind of memory extraction fork.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExtractionKind {
    /// Automatic workspace memory extraction.
    Workspace,
    /// Automatic experience extraction.
    Experience,
    /// Dream consolidation.
    Dream,
}

impl ExtractionKind {
    /// Stable marker value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Experience => "experience",
            Self::Dream => "dream",
        }
    }

    /// Parse a marker value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "workspace" => Some(Self::Workspace),
            "experience" => Some(Self::Experience),
            "dream" => Some(Self::Dream),
            _ => None,
        }
    }
}

/// Policy attached to one extraction fork.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractionForkPolicy {
    /// Extraction kind.
    pub kind: ExtractionKind,
    /// Memory directory writable by the extractor.
    pub memory_dir: String,
    /// Workspace directory used to resolve relative Write/Edit paths.
    pub workspace_dir: String,
}

fn encode_hex(value: &str) -> String {
    let mut output = String::with_capacity(value.len() * 2_usize);
    for byte in value.as_bytes() {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn decode_hex(value: &str) -> Option<String> {
    if !value.len().is_multiple_of(2_usize) {
        return None;
    }
    let mut bytes = Vec::with_capacity(value.len() / 2_usize);
    let raw = value.as_bytes();
    let mut index = 0_usize;
    while index < raw.len() {
        let high = (raw[index] as char).to_digit(16)?;
        let low = (raw[index + 1_usize] as char).to_digit(16)?;
        bytes.push(u8::try_from(high * 16_u32 + low).ok()?);
        index += 2_usize;
    }
    String::from_utf8(bytes).ok()
}

/// Build the internal marker for one extraction fork.
pub fn extraction_marker(kind: ExtractionKind, memory_dir: &str, workspace_dir: &str) -> String {
    format!(
        "{EXTRACTION_MARKER_PREFIX} kind={} memory_dir={} workspace_dir={} -->",
        kind.as_str(),
        encode_hex(memory_dir),
        encode_hex(workspace_dir)
    )
}

/// Append the internal marker to an extraction prompt.
pub fn append_extraction_marker(prompt: &str, marker: &str) -> String {
    format!("{prompt}\n{marker}")
}

/// Parse the first extraction marker in text.
pub fn parse_extraction_marker(text: &str) -> Option<ExtractionForkPolicy> {
    let start = text.find(EXTRACTION_MARKER_PREFIX)?;
    let rest = &text[start + EXTRACTION_MARKER_PREFIX.len()..];
    let end = rest.find("-->")?;
    let body = rest[..end].trim();
    let mut kind = None;
    let mut memory_dir = None;
    let mut workspace_dir = None;
    for token in body.split_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        match key {
            "kind" => kind = ExtractionKind::parse(value),
            "memory_dir" => memory_dir = decode_hex(value),
            "workspace_dir" => workspace_dir = decode_hex(value),
            _ => {}
        }
    }
    Some(ExtractionForkPolicy {
        kind: kind?,
        memory_dir: memory_dir?,
        workspace_dir: workspace_dir?,
    })
}

/// Whether a session message is the extraction task prompt carrying the marker.
pub fn message_has_marker(message: &Message, marker: &str) -> bool {
    let Message::User(conversation) = message else {
        return false;
    };
    conversation.content.iter().any(|block| match block {
        MessageBlock::Text { text } => text.contains(marker),
        _ => false,
    })
}

#[derive(Default)]
struct GuardState {
    policies: HashMap<String, ExtractionForkPolicy>,
    cleaned: HashSet<String>,
}

/// Runtime state shared by the extraction listeners in one memory plugin.
#[derive(Default)]
pub struct ExtractionForkGuard {
    state: Mutex<GuardState>,
}

impl ExtractionForkGuard {
    /// Create empty guard state.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, GuardState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Register one extraction fork policy keyed by its child session id.
    pub fn register(&self, session_id: &str, policy: ExtractionForkPolicy) {
        self.lock().policies.insert(session_id.to_owned(), policy);
    }

    /// Look up the extraction fork policy for a session id.
    pub fn policy_for_session(&self, session_id: &str) -> Option<ExtractionForkPolicy> {
        self.lock().policies.get(session_id).cloned()
    }

    /// Whether inherited-history cleanup still needs to run for this session.
    pub fn cleanup_pending(&self, session_id: &str) -> bool {
        !self.lock().cleaned.contains(session_id)
    }

    /// Mark inherited-history cleanup as completed for this session.
    pub fn mark_cleaned(&self, session_id: &str) {
        self.lock().cleaned.insert(session_id.to_owned());
    }

    /// Remove all state for a finished session or disposed agent.
    pub fn remove_session(&self, session_id: &str) {
        let mut state = self.lock();
        state.policies.remove(session_id);
        state.cleaned.remove(session_id);
    }
}
