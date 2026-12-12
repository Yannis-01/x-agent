//! Spawn-backed queries and the selected ordinary five-field Grep model tool.
//! Root and match metadata observations use the shared filesystem provider;
//! no direct file I/O or OCC updates occur here.
mod observation;
mod parser;
pub(crate) mod tool;
use crate::kia_files::{KiaFileInterceptor, KiaFileVerdict, KiaFilesError, KiaFilesRequest};
use crate::search::{self, SearchProcess};
use cordis_plugin_sdk::GenerationCancellation;
use core_contracts::CancellationToken;
use fs_contracts::FileSystemService;
use fs_contracts::FsEntryType;
use observation::{ObservationError, Observer};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    num::NonZeroUsize,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, UNIX_EPOCH},
};
use subprocess_contracts::{SubprocessEnvironment, SubprocessExecutorService};
use tool_execution_contracts::*;

/// Trusted assembly data. The main cwd is independent of a query's search root.
#[derive(Clone, Debug)]
pub struct GrepEngineOptions {
    pub program: OsString,
    pub environment: SubprocessEnvironment,
    pub main_cwd: PathBuf,
    pub follow: bool,
    pub timeout: Duration,
    pub termination_grace: Duration,
    pub capture_bytes: NonZeroUsize,
    pub max_input_bytes: NonZeroUsize,
}
impl GrepEngineOptions {
    pub(crate) fn validate(&self) -> Result<(), ToolRuntimeError> {
        normalize(&self.main_cwd)?;
        if self.program.is_empty()
            || self.program.as_encoded_bytes().contains(&0)
            || self.timeout.is_zero()
            || self.termination_grace.is_zero()
            || Instant::now().checked_add(self.timeout).is_none()
            || Instant::now().checked_add(self.termination_grace).is_none()
        {
            return Err(invalid("invalid search engine limits or program"));
        }
        Ok(())
    }
}
/// Local pagination; zero head_limit means no result-count cap within the
/// independently bounded complete capture. Offsets apply before KIA filtering.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GrepPage {
    pub head_limit: u32,
    pub offset: u32,
}
impl Default for GrepPage {
    fn default() -> Self {
        Self {
            head_limit: 250,
            offset: 0,
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GrepMode {
    Content(GrepPage),
    Count(GrepPage),
    FilesWithMatches(GrepPage),
}
#[derive(Clone, Debug)]
pub struct GrepQuery {
    pub pattern: String,
    pub path: PathBuf,
    pub mode: GrepMode,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GrepLine {
    pub path: PathBuf,
    pub line_number: u64,
    pub text: String,
    pub truncated: bool,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GrepFileCount {
    pub path: PathBuf,
    pub matched_lines: u64,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GrepEngineOutput {
    Content {
        lines: Vec<GrepLine>,
        truncated: bool,
    },
    Count {
        files: Vec<GrepFileCount>,
        total_matches: u64,
        matched_files: usize,
        truncated: bool,
    },
    /// All matches are observed before ordering and pagination; KIA filtering
    /// applies afterward. This is query data, not model tool registration.
    Files {
        paths: Vec<PathBuf>,
        truncated: bool,
    },
}
/// Immutable component consuming only the shared production ports. Its caller
/// owns the generation; concrete providers remain application/dev dependencies.
#[derive(Clone)]
pub struct GrepEngine {
    options: GrepEngineOptions,
    subprocess: Arc<SubprocessExecutorService>,
    kia: Arc<dyn KiaFileInterceptor>,
    files: Arc<FileSystemService>,
}
pub(super) fn failure(detail: impl Into<String>) -> ToolRuntimeError {
    ToolRuntimeError::Execution {
        detail: detail.into(),
    }
}
fn invalid(detail: &str) -> ToolRuntimeError {
    ToolRuntimeError::InvalidInput {
        name: ToolName::new("Grep").expect("literal"),
        detail: detail.into(),
    }
}
pub(super) fn normalize(path: &Path) -> Result<PathBuf, ToolRuntimeError> {
    if !path.is_absolute() || path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(invalid("search paths must be absolute and NUL-free"));
    }
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            part => result.push(part.as_os_str()),
        }
    }
    Ok(result)
}
fn inside(path: &Path, cwd: &Path) -> bool {
    if cfg!(windows) {
        let mut parts = path.components();
        cwd.components().all(|base| {
            parts.next().is_some_and(|part| {
                match (part.as_os_str().to_str(), base.as_os_str().to_str()) {
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    _ => part == base,
                }
            })
        })
    } else {
        path.starts_with(cwd)
    }
}
impl GrepEngine {
    pub fn new(
        mut options: GrepEngineOptions,
        subprocess: Arc<SubprocessExecutorService>,
        kia: Arc<dyn KiaFileInterceptor>,
        files: Arc<FileSystemService>,
    ) -> Result<Self, ToolRuntimeError> {
        options.main_cwd = normalize(&options.main_cwd)?;
        options.validate()?;
        Ok(Self {
            options,
            subprocess,
            kia,
            files,
        })
    }
    /// Execute a complete bounded query after a real root metadata preflight.
    pub async fn execute(
        &self,
        query: GrepQuery,
        context: &ToolCallContext,
        generation: &GenerationCancellation,
    ) -> Result<GrepEngineOutput, ToolRuntimeError> {
        if query.pattern.is_empty()
            || query.pattern.as_bytes().contains(&0)
            || query
                .pattern
                .len()
                .checked_add(query.path.as_os_str().as_encoded_bytes().len())
                .is_none_or(|bytes| bytes > self.options.max_input_bytes.get())
        {
            return Err(invalid(
                "pattern/path must be nonempty, NUL-free and within their byte budget",
            ));
        }
        let path = normalize(&query.path)?;
        let deadline = Instant::now()
            .checked_add(self.options.timeout)
            .ok_or_else(|| invalid("search timeout exceeds the host clock"))?
            .min(context.request().deadline);
        let observer = Observer {
            files: &self.files,
            context,
            generation,
            deadline,
            stop: CancellationToken::new(),
        };
        match observer.stat(&path).await {
            Ok(Some(metadata))
                if matches!(metadata.kind, FsEntryType::File | FsEntryType::Directory) => {}
            Ok(_) => {
                return Err(invalid(
                    "search root must be an existing regular file or directory",
                ));
            }
            Err(ObservationError::Control(error)) => return Err(error),
            Err(ObservationError::Environment(code)) => {
                return Err(failure(format!(
                    "search root observation failed: {}",
                    code.as_str()
                )));
            }
        }
        let mut args = vec![
            OsString::from("--no-config"),
            "--json".into(),
            "--hidden".into(),
            "--sort=path".into(),
            "--color=never".into(),
            format!("--regexp={}", query.pattern).into(),
        ];
        if self.options.follow {
            args.push("--follow".into());
        }
        args.push("--".into());
        args.push(path.into_os_string());
        let result = search::run(SearchProcess {
            subprocess: &self.subprocess,
            program: &self.options.program,
            env: self.options.environment.clone(),
            cwd: self.options.main_cwd.clone(),
            args,
            context,
            generation,
            deadline,
            grace: self.options.termination_grace,
            output_limit: self.options.capture_bytes.get(),
        })
        .await?;
        search::active(context, generation, deadline)?;
        for stream in [&result.stdout, &result.stderr] {
            if stream.truncated
                || stream.total_bytes != stream.bytes.len() as u64
                || stream.bytes.len() > self.options.capture_bytes.get()
            {
                return Err(failure("search output exceeded complete capture budget"));
            }
        }
        if result.signal.is_some() || !matches!(result.exit_code, Some(0 | 1)) {
            return Err(failure("search engine did not complete successfully"));
        }
        let mut rows = parser::parse(&result.stdout.bytes, &self.options.main_cwd)?;
        if (result.exit_code == Some(1)) != rows.is_empty() {
            return Err(failure(
                "search exit status disagrees with its complete matches",
            ));
        }
        let output = match query.mode {
            GrepMode::FilesWithMatches(page) => {
                let mut seen = HashSet::new();
                let mut files = Vec::new();
                for row in rows
                    .into_iter()
                    .filter(|row| seen.insert(row.absolute.clone()))
                {
                    let modified = match observer.stat(&row.absolute).await {
                        Ok(Some(metadata)) if metadata.kind == FsEntryType::File => {
                            metadata.modified.unwrap_or(UNIX_EPOCH)
                        }
                        Ok(_) | Err(ObservationError::Environment(_)) => UNIX_EPOCH,
                        Err(ObservationError::Control(error)) => return Err(error),
                    };
                    files.push((row, modified));
                }
                files.sort_by(|(a, a_time), (b, b_time)| {
                    b_time.cmp(a_time).then_with(|| a.absolute.cmp(&b.absolute))
                });
                let truncated = page_rows(&mut files, page);
                let denied = self
                    .denied(
                        files.iter().map(|(row, _)| &row.absolute),
                        context,
                        generation,
                        deadline,
                    )
                    .await?;
                GrepEngineOutput::Files {
                    paths: files
                        .into_iter()
                        .filter(|(row, _)| !denied.contains(&row.absolute))
                        .map(|(row, _)| row.line.path)
                        .collect(),
                    truncated,
                }
            }
            GrepMode::Content(page) => {
                let truncated = page_rows(&mut rows, page);
                let denied = self
                    .denied(
                        rows.iter().map(|r| &r.absolute),
                        context,
                        generation,
                        deadline,
                    )
                    .await?;
                GrepEngineOutput::Content {
                    lines: rows
                        .into_iter()
                        .filter(|r| !denied.contains(&r.absolute))
                        .map(|r| r.line)
                        .collect(),
                    truncated,
                }
            }
            GrepMode::Count(page) => {
                let mut files: Vec<(PathBuf, GrepFileCount)> = Vec::new();
                let mut indices = HashMap::new();
                for row in rows {
                    let index = *indices.entry(row.absolute.clone()).or_insert_with(|| {
                        files.push((
                            row.absolute,
                            GrepFileCount {
                                path: row.line.path,
                                matched_lines: 0,
                            },
                        ));
                        files.len() - 1
                    });
                    files[index].1.matched_lines += 1;
                }
                let truncated = page_rows(&mut files, page);
                let denied = self
                    .denied(files.iter().map(|r| &r.0), context, generation, deadline)
                    .await?;
                let files: Vec<_> = files
                    .into_iter()
                    .filter(|r| !denied.contains(&r.0))
                    .map(|r| r.1)
                    .collect();
                GrepEngineOutput::Count {
                    total_matches: files.iter().map(|f| f.matched_lines).sum(),
                    matched_files: files.len(),
                    files,
                    truncated,
                }
            }
        };
        search::active(context, generation, deadline)?;
        Ok(output)
    }
    async fn denied<'a>(
        &self,
        paths: impl Iterator<Item = &'a PathBuf>,
        context: &ToolCallContext,
        generation: &GenerationCancellation,
        deadline: Instant,
    ) -> Result<HashSet<PathBuf>, ToolRuntimeError> {
        let mut seen = HashSet::new();
        let targets: Vec<_> = paths
            .filter(|p| !inside(p, &self.options.main_cwd) && seen.insert((*p).clone()))
            .take(50)
            .cloned()
            .collect();
        if targets.is_empty() {
            return Ok(HashSet::new());
        }
        search::active(context, generation, deadline)?;
        let stop = CancellationToken::new();
        let mut request_context = context.request().clone();
        request_context.cancellation_token = stop.clone();
        request_context.deadline = deadline;
        let waiting = self.kia.intercept_files(KiaFilesRequest {
            context: request_context,
            main_cwd: self.options.main_cwd.clone(),
            files: targets.clone(),
        });
        tokio::pin!(waiting);
        let decisions = tokio::select! { biased;
            error=search::stopped(context,generation,deadline) => { stop.cancel();let _=waiting.await;return Err(error); },
            result=&mut waiting => result.map_err(|error| match error { KiaFilesError::Cancelled=>ToolRuntimeError::Cancelled,KiaFilesError::Timeout=>ToolRuntimeError::Timeout,KiaFilesError::Unavailable=>ToolRuntimeError::Unavailable,error=>failure(format!("KIA result filtering failed: {error}")) })?,
        };
        if decisions.len() != targets.len()
            || decisions
                .iter()
                .enumerate()
                .any(|(i, d)| d.input_index != i || d.path != targets[i])
        {
            return Err(failure("KIA decisions lost their input association"));
        }
        Ok(decisions
            .into_iter()
            .filter(|d| matches!(d.verdict, KiaFileVerdict::Deny { .. }))
            .map(|d| d.path)
            .collect())
    }
}
fn page_rows<T>(rows: &mut Vec<T>, page: GrepPage) -> bool {
    let offset = (page.offset as usize).min(rows.len());
    rows.drain(..offset);
    if page.head_limit == 0 {
        false
    } else {
        let limit = page.head_limit as usize;
        let truncated = rows.len() > limit;
        rows.truncate(limit);
        truncated
    }
}
