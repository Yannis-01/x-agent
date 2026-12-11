use git_contracts::GitError;
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::OnceLock,
    time::Duration,
};
use tokio::{process::Command, time::timeout};

pub const READ_TIMEOUT: Duration = Duration::from_secs(10);
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(120);

pub fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

pub fn canonicalize_clean(path: &Path) -> Result<PathBuf, GitError> {
    std::fs::canonicalize(path)
        .map(strip_verbatim_prefix)
        .map_err(|err| GitError::Io(err.to_string()))
}

#[derive(Debug)]
pub struct GitOutput {
    pub status_code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub struct GitExec {
    explicit_binary: Option<PathBuf>,
    probed: OnceLock<Option<PathBuf>>,
}

impl GitExec {
    pub fn new(explicit_binary: Option<PathBuf>) -> Self {
        Self {
            explicit_binary,
            probed: OnceLock::new(),
        }
    }

    pub fn binary(&self) -> Result<&Path, GitError> {
        if let Some(bin) = self.explicit_binary.as_deref() {
            return Ok(bin);
        }
        let resolved = self.probed.get_or_init(|| probe_git_in_path());
        resolved.as_deref().ok_or(GitError::GitUnavailable)
    }

    pub async fn run<I, S>(
        &self,
        cwd: &Path,
        args: I,
        op_timeout: Duration,
        optional_locks: bool,
    ) -> Result<GitOutput, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let bin = self.binary()?;
        let mut cmd = Command::new(bin);
        cmd.current_dir(cwd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS", "")
            .env("LC_ALL", "C")
            .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        if optional_locks {
            cmd.env("GIT_OPTIONAL_LOCKS", "0");
        }

        let fut = cmd.output();
        let output = timeout(op_timeout, fut)
            .await
            .map_err(|_| GitError::CommandTimeout)?
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    GitError::GitUnavailable
                } else {
                    GitError::Io(err.to_string())
                }
            })?;

        Ok(GitOutput {
            status_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    pub async fn run_checked<I, S>(
        &self,
        cwd: &Path,
        args: I,
        op_timeout: Duration,
        optional_locks: bool,
    ) -> Result<String, GitError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let out = self.run(cwd, args, op_timeout, optional_locks).await?;
        if out.status_code != 0 {
            let detail = out.stderr.lines().next().unwrap_or("git exited non-zero");
            return Err(GitError::CommandFailed(detail.to_owned()));
        }
        Ok(out.stdout)
    }
}

fn probe_git_in_path() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) { "git.exe" } else { "git" };
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
