//! ContextFS to legacy memory batch migration.

use std::{
    fs,
    path::{Path, PathBuf},
};

use context_management_contracts::memory::{
    MemoryError, MemoryMigrationApi, MigrationError, MigrationMapping, MigrationReport,
};

const MARKER_FILE: &str = ".migrated-to-legacy";
const ERROR_LIMIT: usize = 200_usize;

/// ContextFS type to legacy frontmatter type mapping.
pub const REVERSE_TYPE_MAP: &[(&str, &str)] = &[
    ("profile", "user"),
    ("preferences", "feedback"),
    ("entities", "project"),
    ("events", "project"),
    ("experiences", "experience"),
    ("tools", "reference"),
    ("skills", "reference"),
];

fn reverse_type(memory_type: &str) -> Option<&'static str> {
    REVERSE_TYPE_MAP
        .iter()
        .find(|(source, _)| *source == memory_type)
        .map(|(_, legacy)| *legacy)
}

fn truncate_error(error: impl std::fmt::Display) -> String {
    error.to_string().chars().take(ERROR_LIMIT).collect()
}

/// Generate a legacy description: aliases[0] → first content line (100 chars) → title.
pub fn generate_legacy_description(aliases: &[String], content: &str, title: &str) -> String {
    if let Some(alias) = aliases
        .iter()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
    {
        return alias.to_owned();
    }
    if let Some(line) = content.lines().map(str::trim).find(|line| !line.is_empty()) {
        let cleaned = line.trim_start_matches('#').trim();
        if !cleaned.is_empty() {
            return cleaned.chars().take(100_usize).collect();
        }
    }
    title.chars().take(100_usize).collect()
}

fn contextfs_memories_dir(memory_dir: &Path) -> Option<PathBuf> {
    let direct = memory_dir.join("contextfs").join("memories");
    if direct.is_dir() {
        return Some(direct);
    }
    if let Some(parent) = memory_dir.parent() {
        let sibling = parent.join("contextfs").join("memories");
        if sibling.is_dir() {
            return Some(sibling);
        }
    }
    None
}

fn marker_exists(contextfs_dir: &Path) -> bool {
    if contextfs_dir.join(MARKER_FILE).exists() {
        return true;
    }
    contextfs_dir
        .parent()
        .map(|parent| parent.join(MARKER_FILE).exists())
        .unwrap_or(false)
}

fn render_frontmatter(legacy_type: &str, description: &str, layer: Option<&str>) -> String {
    let mut mapping = serde_yaml::Mapping::new();
    mapping.insert(
        serde_yaml::Value::String("type".into()),
        serde_yaml::Value::String(legacy_type.into()),
    );
    mapping.insert(
        serde_yaml::Value::String("description".into()),
        serde_yaml::Value::String(description.into()),
    );
    if let Some(layer) = layer {
        mapping.insert(
            serde_yaml::Value::String("layer".into()),
            serde_yaml::Value::String(layer.into()),
        );
    }
    let yaml = serde_yaml::to_string(&mapping).unwrap_or_default();
    format!("---\n{}---\n", yaml)
}

fn parse_meta(path: &Path) -> Result<serde_json::Value, String> {
    let bytes = fs::read(path).map_err(|error| error.to_string())?;
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

fn meta_string<'a>(meta: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    meta.get(key).and_then(serde_json::Value::as_str)
}

fn meta_aliases(meta: &serde_json::Value) -> Vec<String> {
    meta.get("aliases")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn append_index_entries(
    memory_dir: &Path,
    mappings: &[MigrationMapping],
    descriptions: &[(String, String)],
) -> Result<(), MemoryError> {
    let index_path = memory_dir.join("MEMORY.md");
    let mut content = fs::read_to_string(&index_path).unwrap_or_default();
    let mut changed = false;
    for (mapping, (title, description)) in mappings.iter().zip(descriptions.iter()) {
        let filename = Path::new(&mapping.target_path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if filename.is_empty() || content.contains(&format!("]({filename})")) {
            continue;
        }
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&format!("- [{title}]({filename}) — {description}\n"));
        changed = true;
    }
    if changed {
        fs::write(&index_path, content)?;
    }
    Ok(())
}

/// Perform ContextFS to legacy migration.
pub fn migrate_contextfs_to_legacy(
    memory_dir: &str,
    dry_run: bool,
) -> Result<MigrationReport, MemoryError> {
    let root = Path::new(memory_dir);
    let Some(contextfs_dir) = contextfs_memories_dir(root) else {
        return Ok(MigrationReport::default());
    };
    if marker_exists(&contextfs_dir) {
        return Ok(MigrationReport::default());
    }
    let mut report = MigrationReport::default();
    let mut descriptions = Vec::new();
    let Ok(type_entries) = fs::read_dir(&contextfs_dir) else {
        return Err(MemoryError::DirUnavailable);
    };
    let mut type_dirs: Vec<PathBuf> = type_entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    type_dirs.sort();
    for type_dir in type_dirs {
        let Some(memory_type) = type_dir
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        let Some(legacy_type) = reverse_type(&memory_type) else {
            let Ok(entries) = fs::read_dir(&type_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    report.skipped_count = report.skipped_count.saturating_add(1_u32);
                }
            }
            continue;
        };
        let Ok(slug_entries) = fs::read_dir(&type_dir) else {
            continue;
        };
        let mut slug_dirs: Vec<PathBuf> = slug_entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        slug_dirs.sort();
        for slug_dir in slug_dirs {
            let source_path = slug_dir.to_string_lossy().into_owned();
            let meta = match parse_meta(&slug_dir.join(".meta.json")) {
                Ok(meta) => meta,
                Err(error) => {
                    report.errors.push(MigrationError {
                        path: source_path,
                        error: truncate_error(error),
                    });
                    continue;
                }
            };
            let state = meta_string(&meta, "state").unwrap_or("active");
            if state != "active" {
                report.skipped_count = report.skipped_count.saturating_add(1_u32);
                continue;
            }
            let Some(slug) = slug_dir
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
            else {
                report.skipped_count = report.skipped_count.saturating_add(1_u32);
                continue;
            };
            let content = match fs::read_to_string(slug_dir.join("content.md")) {
                Ok(content) => content,
                Err(error) => {
                    report.errors.push(MigrationError {
                        path: source_path,
                        error: truncate_error(error),
                    });
                    continue;
                }
            };
            let title = meta_string(&meta, "title")
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(&slug)
                .to_owned();
            let aliases = meta_aliases(&meta);
            let description = generate_legacy_description(&aliases, &content, &title);
            let legacy_type = legacy_type.to_owned();
            let target_path = root.join(format!("{slug}.md"));
            if !dry_run {
                fs::create_dir_all(root)?;
                let layer = meta_string(&meta, "layer");
                let text = format!(
                    "{}{}",
                    render_frontmatter(&legacy_type, &description, layer),
                    content.trim()
                );
                fs::write(&target_path, format!("{text}\n"))?;
            }
            report.mappings.push(MigrationMapping {
                source_path,
                target_path: target_path.to_string_lossy().into_owned(),
                memory_type: memory_type.clone(),
                legacy_type,
                title: title.clone(),
            });
            descriptions.push((title, description));
            report.migrated_count = report.migrated_count.saturating_add(1_u32);
        }
    }
    if !dry_run {
        append_index_entries(root, &report.mappings, &descriptions)?;
        let marker_path = contextfs_dir.join(MARKER_FILE);
        let _ = fs::write(marker_path, b"");
    }
    Ok(report)
}

/// Service implementation.
#[derive(Debug, Clone, Default)]
pub struct MemoryMigration;

impl MemoryMigration {
    /// Create a migration service.
    pub fn new(_config: crate::memory_migration::MemoryMigrationConfig) -> Self {
        Self
    }

    /// Whether the directory has already been migrated.
    pub fn is_migrated(&self, memory_dir: &str) -> bool {
        contextfs_memories_dir(Path::new(memory_dir))
            .map(|dir| marker_exists(&dir))
            .unwrap_or(false)
    }
}

impl MemoryMigrationApi for MemoryMigration {
    fn migrate_contextfs_to_legacy(
        &self,
        memory_dir: &str,
        dry_run: bool,
    ) -> Result<MigrationReport, MemoryError> {
        migrate_contextfs_to_legacy(memory_dir, dry_run)
    }
    fn dry_run_contextfs_to_legacy(
        &self,
        memory_dir: &str,
    ) -> Result<MigrationReport, MemoryError> {
        migrate_contextfs_to_legacy(memory_dir, true)
    }
    fn is_migrated(&self, memory_dir: &str) -> bool {
        self.is_migrated(memory_dir)
    }
}
