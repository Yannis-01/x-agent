use cordis_kernel::{GenerationCancellation, Service};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    time::{Duration, Instant, SystemTime},
};

const MAX_BYTES: usize = 16 * 1024;
const MAX_ENTRIES: usize = 128;

/// Only an agent-owned, temporary fixture is writable in this example.
pub struct Workspace {
    root: PathBuf,
    _temporary: Option<tempfile::TempDir>,
    host_bash: bool,
}

impl Service for Workspace {
    const NAME: &'static str = "tutorial.agent.workspace";
}

impl Workspace {
    pub fn demo() -> io::Result<Self> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        fs::write(root.join("notes.txt"), "TODO: review this note.\n")?;
        Ok(Self {
            root,
            _temporary: Some(dir),
            host_bash: false,
        })
    }

    pub fn read_only(path: &Path) -> io::Result<Self> {
        let root = path.canonicalize()?;
        if !root.is_dir() {
            return Err(io::Error::other("workspace must be a directory"));
        }
        Ok(Self {
            root,
            _temporary: None,
            host_bash: false,
        })
    }

    /// Opt in to unsandboxed host execution for this demo workspace.
    pub fn with_host_bash(mut self) -> Self {
        self.host_bash = self.can_edit();
        self
    }

    pub(crate) fn host_bash(&self) -> bool {
        self.host_bash
    }

    pub fn can_edit(&self) -> bool {
        self._temporary.is_some()
    }
}

#[derive(Clone, Debug)]
pub enum ToolCall {
    Bash {
        command: String,
    },
    BashExec {
        command: String,
        args: Vec<String>,
    },
    ListTree,
    SystemTime,
    Search {
        query: String,
    },
    Read {
        path: String,
    },
    Edit {
        path: String,
        old: String,
        new: String,
    },
}

pub struct FileTools(Arc<Workspace>, GenerationCancellation);
impl Service for FileTools {
    const NAME: &'static str = "tutorial.agent.tools";
}

impl FileTools {
    pub(crate) fn new(workspace: Arc<Workspace>, generation: GenerationCancellation) -> Self {
        Self(workspace, generation)
    }
    pub(crate) fn workspace(&self) -> &Workspace {
        &self.0
    }

    pub fn invoke(&self, call: &ToolCall) -> io::Result<String> {
        if self.1.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "tools generation is closed",
            ));
        }
        match call {
            ToolCall::Bash { command } => self.bash(command),
            ToolCall::BashExec { command, args } => self.bash_exec(command, args),
            ToolCall::ListTree => self.list_tree(),
            ToolCall::SystemTime => Ok(chrono::DateTime::<chrono::Utc>::from(SystemTime::now())
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
            ToolCall::Search { query } => self.search(query),
            ToolCall::Read { path } => read_text(&self.resolve(path)?),
            ToolCall::Edit { path, old, new } => self.edit(path, old, new),
        }
    }

    fn bash(&self, command: &str) -> io::Result<String> {
        let script = match command {
            "pwd" => "builtin pwd -P",
            "ls" => r#"shopt -s nullglob; for entry in *; do builtin printf '%s\n' "$entry"; done"#,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "bash supports only pwd and ls",
                ));
            }
        };
        if !self.0.can_edit() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "bash is only available in the temporary demo workspace",
            ));
        }
        let executable = bash_executable().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Bash not found; on Windows install Git for Windows and put Git on PATH",
            )
        })?;
        let mut process = Command::new(executable);
        process.env_clear();
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            process.env("SystemRoot", root);
        }
        let output = process
            .args(["--noprofile", "--norc", "-c", script])
            .current_dir(&self.0.root)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()?;
        if !output.status.success() || output.stdout.len() > MAX_BYTES {
            return Err(io::Error::other(
                "bash command failed or exceeded the output limit",
            ));
        }
        String::from_utf8(output.stdout).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    fn bash_exec(&self, command: &str, args: &[String]) -> io::Result<String> {
        if !self.0.host_bash() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "host bash is disabled",
            ));
        }
        validate_bash_args(command, args)?;
        let executable = bash_executable()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Bash not found"))?;
        let mut process = Command::new(&executable);
        process.env_clear();
        let mut paths = Vec::new();
        #[cfg(windows)]
        {
            if let Some(root) = std::env::var_os("SystemRoot") {
                process.env("SystemRoot", root);
            }
            if let Some(root) = executable.parent().and_then(Path::parent) {
                paths.push(root.join("usr/bin"));
                paths.push(root.join("mingw64/bin"));
            }
        }
        if let Some(path) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&path).filter(|path| path.is_absolute()));
        }
        let path = std::env::join_paths(paths).map_err(io::Error::other)?;
        let mut child = process
            .env("PATH", path)
            .args([
                "--noprofile",
                "--norc",
                "-c",
                r#"exec "$@" 2>&1"#,
                "agent-bash",
                command,
            ])
            .args(args)
            .current_dir(&self.0.root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let (send, recv) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let result = stdout
                .take((MAX_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .map(|_| bytes);
            let _ = send.send(result);
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let result = (|| {
            let mut output = None;
            loop {
                if output.is_none() {
                    match recv.try_recv() {
                        Ok(bytes) => {
                            let bytes = bytes?;
                            if bytes.len() > MAX_BYTES {
                                return Err(io::Error::other("bash output exceeds 16 KiB"));
                            }
                            output = Some(bytes);
                        }
                        Err(mpsc::TryRecvError::Empty) => {}
                        Err(mpsc::TryRecvError::Disconnected) => {
                            return Err(io::Error::other("bash output reader stopped"));
                        }
                    }
                }
                if let Some(status) = child.try_wait()? {
                    if let Some(bytes) = output.take() {
                        return Ok(format!("{status}\n{}", String::from_utf8_lossy(&bytes)));
                    }
                }
                if self.1.is_cancelled() {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "tools generation is closed",
                    ));
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "bash exceeded 10 seconds",
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    }

    fn list_tree(&self) -> io::Result<String> {
        let mut output = String::from(".\n");
        let mut visited = 0;
        append_tree(&self.0.root, &self.0.root, 1, &mut visited, &mut output)?;
        Ok(output)
    }

    fn resolve(&self, relative: &str) -> io::Result<PathBuf> {
        let mut path = self.0.root.clone();
        if relative.is_empty() || relative.contains(':') {
            return Err(io::Error::other("expected a workspace-relative file path"));
        }
        for part in Path::new(relative).components() {
            let Component::Normal(part) = part else {
                return Err(io::Error::other("expected a workspace-relative file path"));
            };
            path.push(part);
            if redirected(&fs::symlink_metadata(&path)?) {
                return Err(io::Error::other("links are not supported"));
            }
        }
        let path = path.canonicalize()?;
        if !path.starts_with(&self.0.root) || !path.is_file() {
            return Err(io::Error::other(
                "expected a regular file inside the workspace",
            ));
        }
        Ok(path)
    }

    fn search(&self, query: &str) -> io::Result<String> {
        if query.trim().is_empty() || query.len() > 256 {
            return Err(io::Error::other("search query must contain 1 to 256 bytes"));
        }
        let mut pending = vec![self.0.root.clone()];
        let mut visited = 0;
        let mut matches = Vec::new();
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(directory)? {
                visited += 1;
                if visited > MAX_ENTRIES {
                    return Err(io::Error::other("search entry budget exceeded"));
                }
                let entry = entry?;
                let name = entry.file_name();
                if name.to_string_lossy().starts_with('.') || name == "target" {
                    continue;
                }
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path)?;
                if redirected(&metadata) {
                    continue;
                }
                let path = path.canonicalize()?;
                if !path.starts_with(&self.0.root) {
                    continue;
                }
                if metadata.is_dir() {
                    pending.push(path);
                } else if metadata.is_file() && metadata.len() <= MAX_BYTES as u64 {
                    match read_text(&path) {
                        Ok(text) if text.contains(query) => matches.push(
                            path.strip_prefix(&self.0.root)
                                .expect("checked root")
                                .display()
                                .to_string(),
                        ),
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::InvalidData => {}
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        matches.sort();
        Ok(matches.join("\n"))
    }

    fn edit(&self, relative: &str, old: &str, new: &str) -> io::Result<String> {
        if !self.0.can_edit() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "workspace is read-only",
            ));
        }
        let path = self.resolve(relative)?;
        let text = read_text(&path)?;
        if old.is_empty() || text.matches(old).count() != 1 {
            return Err(io::Error::other("old text must match exactly once"));
        }
        if text.len() - old.len() + new.len() > MAX_BYTES {
            return Err(io::Error::other("edit exceeds file size limit"));
        }
        let mut staged =
            tempfile::NamedTempFile::new_in(path.parent().expect("validated file path"))?;
        staged.write_all(text.replacen(old, new, 1).as_bytes())?;
        staged.persist(path).map_err(|error| error.error)?;
        Ok("Replaced one occurrence.".into())
    }
}

pub(crate) fn validate_bash_args(command: &str, args: &[String]) -> io::Result<()> {
    if !command
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        || command.len() > 128
        || !command
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b))
        || args.len() > 32
        || args
            .iter()
            .any(|arg| arg.len() > 1024 || arg.contains('\0'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bash expects a bare command name and up to 32 arguments",
        ));
    }
    Ok(())
}

fn bash_executable() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        // Avoid the Windows bash.exe WSL shim: use Git for Windows' native Bash.
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .filter(|dir| dir.is_absolute() && dir.join("git.exe").is_file())
            .filter_map(|dir| dir.parent().map(|root| root.join("bin/bash.exe")))
            .find(|path| path.is_file())
    }
    #[cfg(not(windows))]
    {
        ["/bin/bash", "/usr/bin/bash"]
            .into_iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())
    }
}

fn append_tree(
    root: &Path,
    dir: &Path,
    depth: usize,
    visited: &mut usize,
    output: &mut String,
) -> io::Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        *visited += 1;
        if *visited > MAX_ENTRIES {
            return Err(io::Error::other("tree entry budget exceeded"));
        }
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') || name == "target" {
            continue;
        }
        entries.push((name, entry.path()));
    }
    entries.sort_unstable();
    for (name, path) in entries {
        let metadata = fs::symlink_metadata(&path)?;
        if redirected(&metadata) || !(metadata.is_dir() || metadata.is_file()) {
            continue;
        }
        let path = path.canonicalize()?;
        if !path.starts_with(root) {
            continue;
        }
        output.push_str(&"  ".repeat(depth));
        for ch in name.to_string_lossy().chars() {
            if ch.is_control() {
                output.extend(ch.escape_default());
            } else {
                output.push(ch);
            }
        }
        if metadata.is_dir() {
            output.push('/');
        }
        output.push('\n');
        if output.len() > MAX_BYTES {
            return Err(io::Error::other("tree output exceeds 16 KiB"));
        }
        if metadata.is_dir() {
            append_tree(root, &path, depth + 1, visited, output)?;
        }
    }
    Ok(())
}

fn read_text(path: &Path) -> io::Result<String> {
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    let mut bytes = Vec::new();
    file.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::other("file exceeds 16 KiB"));
    }
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn redirected(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        return metadata.file_attributes() & 0x400 != 0; // Reparse point (including junctions).
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}
