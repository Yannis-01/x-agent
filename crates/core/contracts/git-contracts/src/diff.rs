//! Read-only working tree comparisons against the checked-out HEAD.
use std::path::PathBuf;

/// Selects how much file content to return in addition to line counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitDiffFormat {
    /// Only metadata and line counts.
    Stats,
    /// Unified patch including file headers.
    Patch,
    /// Structured diff hunks.
    Hunks,
}

/// Compare the checkout containing `cwd`, including its untracked files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitDiffRequest {
    /// Directory inside the desired checkout.
    pub cwd: PathBuf,
    /// Shape of the content returned for each file.
    pub format: GitDiffFormat,
    /// Number of unchanged lines around each edit.
    pub context_lines: u32,
}

/// Net state of a path relative to HEAD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitFileStatus {
    /// New tracked path.
    Added,
    /// Changed content, mode or type, including unresolved merge edits.
    Modified,
    /// Removed tracked path.
    Deleted,
    /// Git detected a rename.
    Renamed,
    /// New path absent from the index and not ignored.
    Untracked,
}

/// A contiguous change with Git line numbering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitDiffHunk {
    /// First old line (zero is possible for insertions).
    pub old_start: u64,
    /// Old lines covered.
    pub old_lines: u64,
    /// First new line (zero is possible for deletions).
    pub new_start: u64,
    /// New lines covered.
    pub new_lines: u64,
    /// Unified diff lines, with operation prefixes and no-final-newline markers.
    pub lines: Vec<String>,
}

/// One changed file. Paths are relative to the actual worktree root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitFileDiff {
    /// Path after the change, or the deleted path.
    pub path: PathBuf,
    /// Previous path when Git detected a rename.
    pub old_path: Option<PathBuf>,
    /// Change classification.
    pub status: GitFileStatus,
    /// Added lines, zero for binary data.
    pub additions: u64,
    /// Removed lines, zero for binary data.
    pub deletions: u64,
    /// Unified patch when requested and available.
    pub patch: Option<String>,
    /// Structured hunks when requested and available.
    pub hunks: Vec<GitDiffHunk>,
    /// Git or the content probe identified binary data.
    pub is_binary: bool,
    /// Content exceeded the per-file limit.
    pub is_large_file: bool,
    /// Some content was omitted due to safety or size limits.
    pub is_truncated: bool,
}

/// Comparison result for one actual checkout, which may be a linked worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitDiffResult {
    /// Absolute top-level directory of the selected checkout.
    pub current_root: PathBuf,
    /// Changed files ordered by path.
    pub files: Vec<GitFileDiff>,
    /// At least one file or some requested content was omitted.
    pub is_truncated: bool,
}
