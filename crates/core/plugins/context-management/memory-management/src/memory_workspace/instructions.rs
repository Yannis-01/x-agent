//! Base instruction discovery (AGENTS/CLAUDE/rules) and attachment rendering.

use std::path::{Path, PathBuf};

use context_management_contracts::{
    context::context_attachments::AttachmentSerializeService,
    memory::{MemoryFileInfo, MemoryFrontmatterType, MemoryLayer, MemoryType},
    session::{AttachmentMessage, AttachmentMessageExt, SessionError},
};
use model_access_contracts::inference::{AdapterMessage, MessageContent, Role};

use crate::memory_workspace::config::MemoryWorkspaceConfig;

/// Attachment subtype for workspace (project/local/additional) instructions.
pub const ATTACHMENT_INSTRUCTIONS: &str = "instructions";
/// Attachment subtype for managed/user global instructions.
pub const ATTACHMENT_GLOBAL_INSTRUCTIONS: &str = "global_instructions";

const INSTRUCTION_FILENAMES: [&str; 4] = [
    "AGENTS.md",
    "AGENTS.local.md",
    "CLAUDE.md",
    "CLAUDE.local.md",
];
const LAYER_RULE_DIRS: [&str; 3] = ["rules", ".cac/rules", ".claude/rules"];
const PROJECT_RULE_DIRS: [&str; 2] = [".cac/rules", ".claude/rules"];
const PROJECT_INSTRUCTION_PATHS: [&str; 5] = [
    "AGENTS.md",
    ".cac/AGENTS.md",
    "CLAUDE.md",
    ".cac/CLAUDE.md",
    ".claude/CLAUDE.md",
];
const LOCAL_INSTRUCTION_PATHS: [&str; 4] = [
    "AGENTS.local.md",
    ".cac/AGENTS.local.md",
    "CLAUDE.local.md",
    ".cac/CLAUDE.local.md",
];
const COMPAT_INSTRUCTION_NAMES: [&str; 2] = ["CLAUDE.md", "CLAUDE.local.md"];

fn child_paths(base: &Path, relative: &[&str]) -> Vec<PathBuf> {
    relative.iter().map(|item| base.join(item)).collect()
}

/// Instruction files directly under a managed/user/additional layer directory.
pub(crate) fn layer_instruction_files(base: &Path) -> Vec<PathBuf> {
    child_paths(base, &INSTRUCTION_FILENAMES)
}

/// Rules directories directly under a managed/user/additional layer directory.
pub(crate) fn layer_rule_dirs(base: &Path) -> Vec<PathBuf> {
    child_paths(base, &LAYER_RULE_DIRS)
}

/// Project instruction files for one ancestor directory.
pub(crate) fn project_instruction_files(base: &Path) -> Vec<PathBuf> {
    child_paths(base, &PROJECT_INSTRUCTION_PATHS)
}

/// Project-local instruction files for one ancestor directory.
pub(crate) fn local_instruction_files(base: &Path) -> Vec<PathBuf> {
    child_paths(base, &LOCAL_INSTRUCTION_PATHS)
}

/// Project rules directories for one ancestor directory.
pub(crate) fn project_rule_dirs(base: &Path) -> Vec<PathBuf> {
    child_paths(base, &PROJECT_RULE_DIRS)
}

/// Compatibility instruction files under a `~/.claude`-style directory.
pub(crate) fn compat_instruction_files(base: &Path) -> Vec<PathBuf> {
    child_paths(base, &COMPAT_INSTRUCTION_NAMES)
}

/// Compatibility rules directory under a `~/.claude`-style directory.
pub(crate) fn compat_rule_dir(base: &Path) -> PathBuf {
    base.join("rules")
}

/// Whether a path lives in a `rules` directory (conditional or persistent rule file).
pub(crate) fn is_rule_file_path(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("rules"))
}

/// Effective layer persistence using the rules fallback semantics.
pub(crate) fn effective_layer_is_persistent(
    kind: Option<MemoryFrontmatterType>,
    layer: Option<MemoryLayer>,
) -> bool {
    match layer {
        Some(layer) => layer == MemoryLayer::Persistent,
        None => matches!(
            kind,
            Some(MemoryFrontmatterType::User | MemoryFrontmatterType::Feedback)
        ),
    }
}

/// Whether a rule file's frontmatter resolves to the persistent layer.
pub(crate) fn rule_file_is_persistent(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| crate::memory_rules::parse_frontmatter(&raw).ok())
        .is_some_and(|parsed| parsed.effective_layer() == MemoryLayer::Persistent)
}

fn layer_rank(memory_type: MemoryType) -> u8 {
    match memory_type {
        MemoryType::Managed => 0_u8,
        MemoryType::User => 1_u8,
        MemoryType::Project => 2_u8,
        MemoryType::Local => 3_u8,
        MemoryType::Additional => 4_u8,
        MemoryType::AutoMem | MemoryType::AgentMemory => 5_u8,
    }
}

fn sort_instruction_files(files: &mut [MemoryFileInfo]) {
    files.sort_by_key(|file| layer_rank(file.r#type));
}

/// Discover base instruction and persistent-rule files in stable layer order.
pub fn discover_instruction_files(
    config: &MemoryWorkspaceConfig,
    directory: &str,
) -> Vec<MemoryFileInfo> {
    discover_instruction_files_scoped(config, directory, true)
}

/// Discover base instruction files, optionally excluding managed/user layers.
pub(crate) fn discover_instruction_files_scoped(
    config: &MemoryWorkspaceConfig,
    directory: &str,
    include_global: bool,
) -> Vec<MemoryFileInfo> {
    let mut files: Vec<MemoryFileInfo> =
        crate::memory_workspace::discover::discover_memory_files(config, directory, false)
            .into_iter()
            .filter(|file| {
                matches!(
                    file.r#type,
                    MemoryType::Managed
                        | MemoryType::User
                        | MemoryType::Project
                        | MemoryType::Local
                        | MemoryType::Additional
                )
            })
            .filter(|file| {
                include_global || !matches!(file.r#type, MemoryType::Managed | MemoryType::User)
            })
            .filter(|file| !file.content.trim().is_empty())
            .collect();
    sort_instruction_files(&mut files);
    files
}

/// Render one instruction file as a muted attachment carrying source path and body.
pub(crate) fn instruction_attachment(
    subtype: &str,
    file: &MemoryFileInfo,
) -> Option<AttachmentMessage> {
    let body = file.content.trim();
    if body.is_empty() {
        return None;
    }
    let rendered = format!("Instructions from {}:\n\n{}", file.path, body);
    Some(AttachmentMessage::text(subtype, rendered).with_is_mute(true))
}

/// Serializer for text instruction attachments.
pub struct InstructionAttachmentSerializer;

impl AttachmentSerializeService for InstructionAttachmentSerializer {
    fn serialize_attachment(
        &self,
        attachment: &AttachmentMessage,
    ) -> Result<AdapterMessage, SessionError> {
        let text = attachment
            .content
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                SessionError::InvalidInput(format!(
                    "instruction attachment subtype {:?} has no text content",
                    attachment.subtype
                ))
            })?;
        Ok(AdapterMessage {
            role: Role::User,
            content: MessageContent::Text(text.to_owned()),
        })
    }
}
