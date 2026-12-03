#![allow(dead_code)]

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use tool_execution_contracts::ShellKind;

/// Owns a freshly created directory below the crate's ignored `tmp/`.
pub struct ShellTestDirectory {
    path: PathBuf,
    parent: PathBuf,
}

impl ShellTestDirectory {
    pub fn create() -> Self {
        let parent = std::env::current_dir()
            .expect("runtime test working directory")
            .join("tmp");
        std::fs::create_dir_all(&parent).unwrap();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = parent.join(format!(
            "shell-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&path).unwrap();
        Self { path, parent }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn parent(&self) -> &Path {
        &self.parent
    }
}

impl Drop for ShellTestDirectory {
    fn drop(&mut self) {
        assert!(self.path.is_absolute());
        assert_eq!(self.path.parent(), Some(self.parent()));
        if let Err(error) = std::fs::remove_dir_all(&self.path) {
            eprintln!("retained shell fixture {}: {error}", self.path.display());
        }
    }
}

pub fn programs() -> Vec<(ShellKind, OsString)> {
    let search = std::env::var_os("PATH").unwrap_or_default();
    let directories = std::env::split_paths(&search)
        .filter(|path| path.is_absolute())
        .collect::<Vec<_>>();
    #[cfg(windows)]
    {
        let bash = directories
            .iter()
            .filter_map(|directory| {
                let git = directory.join("git.exe");
                if !git.is_file() {
                    return None;
                }
                let bash = directory.parent()?.join("bin/bash.exe");
                bash.is_file().then(|| bash.into_os_string())
            })
            .next()
            .expect("real Git Bash must be installed for the Windows Shell component suite");
        let powershell = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"))
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        assert!(powershell.is_file(), "real Windows PowerShell 5.1 required");
        vec![
            (ShellKind::Bash, bash),
            (ShellKind::PowerShell, powershell.into_os_string()),
        ]
    }
    #[cfg(not(windows))]
    {
        let bash = directories
            .iter()
            .map(|directory| directory.join("bash"))
            .chain([PathBuf::from("/bin/bash"), PathBuf::from("/usr/bin/bash")])
            .find(|path| path.is_file())
            .expect("real Bash must be installed; /bin/sh is not a substitute");
        let mut result = vec![(ShellKind::Bash, bash.into_os_string())];
        if let Some(powershell) = directories
            .iter()
            .map(|directory| directory.join("pwsh"))
            .find(|path| path.is_file())
        {
            result.push((ShellKind::PowerShell, powershell.into_os_string()));
        }
        result
    }
}
