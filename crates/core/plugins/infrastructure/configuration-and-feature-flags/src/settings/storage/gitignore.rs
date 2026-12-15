use super::{FileTarget, acquire, checked_entry, io_error, load, platform::Directory, publish};
use configuration_and_feature_flags_contracts::settings::SettingsError;
use gix_ignore::{Search, glob::pattern::Case};
use std::{
    cell::Cell,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::Duration,
};

const RULE: &str = ".cac/settings.local.json";
pub(crate) const LOCAL_SETTINGS_GITIGNORE_RULE: &str = ".cac/settings.local.json";
pub(crate) const LOCAL_CAC_GITIGNORE_RULE: &str = ".cac.local.json";

struct RepositoryCase<'a> {
    root: &'a Path,
    resolved: Cell<Option<Case>>,
}

impl RepositoryCase<'_> {
    fn matches(&self, matches: impl Fn(Case) -> bool) -> Result<bool, SettingsError> {
        if let Some(case) = self.resolved.get() {
            return Ok(matches(case));
        }
        let sensitive = matches(Case::Sensitive);
        if sensitive == matches(Case::Fold) {
            return Ok(sensitive);
        }
        let case = self.resolve()?;
        self.resolved.set(Some(case));
        Ok(matches(case))
    }

    fn resolve(&self) -> Result<Case, SettingsError> {
        const UNKNOWN_CASE: &str =
            "cannot determine core.ignoreCase for case-dependent ignore rules";
        let git = |args: &[&str]| -> io::Result<Output> {
            let mut cmd = Command::new("git");
            cmd.arg("-C").arg(self.root).args(args).stdin(Stdio::null());
            // Resolve the selected workspace even if the server inherited another checkout.
            for name in ["GIT_DIR", "GIT_COMMON_DIR", "GIT_WORK_TREE", "GIT_CONFIG"] {
                cmd.env_remove(name);
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            cmd.output()
        };
        let unknown = || SettingsError::InvalidTarget(UNKNOWN_CASE.into());
        let repo = git(&["rev-parse", "--is-inside-work-tree"]).map_err(|_| unknown())?;
        if !repo.status.success() || repo.stdout.trim_ascii() != b"true" {
            return Err(unknown());
        }
        // Ask Git to resolve includes, worktree-specific and global configuration.
        // Git's documented default for a worktree with no configured value is false.
        let config = git(&[
            "config",
            "--type=bool",
            "--get",
            "--default=false",
            "core.ignoreCase",
        ])
        .map_err(|_| unknown())?;
        match (config.status.success(), config.stdout.trim_ascii()) {
            (true, b"true") => Ok(Case::Fold),
            (true, b"false") => Ok(Case::Sensitive),
            _ => Err(unknown()),
        }
    }
}

fn exact_rule(line: &[u8], rule: &str) -> bool {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    line.strip_prefix(b"/").unwrap_or(line) == rule.as_bytes()
}

fn ignored(search: &Search, path: &[u8], directory: bool, case: Case) -> bool {
    search
        .pattern_matching_relative_path(path.into(), Some(directory), case)
        .is_some_and(|m| !m.pattern.is_negative())
}

fn updated_rules(
    original: &[u8],
    root_search: &Search,
    policy: &RepositoryCase<'_>,
    rule: &str,
) -> Result<Option<Vec<u8>>, SettingsError> {
    let bom = b"\xef\xbb\xbf";
    let rules = original.strip_prefix(bom).unwrap_or(original);
    let lines = || rules.split_inclusive(|b| *b == b'\n');
    let check_cac_dir = rule.starts_with(".cac/");
    if lines().any(|line| exact_rule(line, rule))
        && policy.matches(|case| {
            (check_cac_dir && ignored(root_search, b".cac", true, case))
                || ignored(root_search, rule.as_bytes(), false, case)
        })?
    {
        return Ok(None);
    }
    // Move the managed rule past any later negation, including wildcard rules.
    // Preserve other lines byte for byte, including non-UTF-8 paths and the BOM.
    let mut data = original[..original.len() - rules.len()].to_vec();
    for line in lines().filter(|line| !exact_rule(line, rule)) {
        data.extend_from_slice(line);
    }
    let newline = if rules.windows(2).any(|s| s == b"\r\n") {
        &b"\r\n"[..]
    } else {
        &b"\n"[..]
    };
    if data.len() > original.len() - rules.len() && !data.ends_with(b"\n") {
        data.extend_from_slice(newline);
    }
    data.extend_from_slice(rule.as_bytes());
    data.extend_from_slice(newline);
    Ok((data != original).then_some(data))
}

fn root_patterns(root: &Path, raw: &[u8]) -> Result<Search, SettingsError> {
    let source = root.join(".gitignore");
    let mut search = Search::default();
    search
        .add_patterns_buffer(raw, &source, Some(root), Default::default())
        .map_err(|e| io_error(&source, e))?;
    Ok(search)
}

fn add_nested_patterns(
    search: &mut Search,
    root: &Path,
    directory: &Path,
) -> Result<(), SettingsError> {
    let source = directory.join(".gitignore");
    match fs::symlink_metadata(&source) {
        // Git does not follow symlinks to ignore files.
        Ok(m) if m.file_type().is_symlink() => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_error(&source, e)),
        Ok(_) => (),
    }
    let dir = Directory::open(directory, false).map_err(|e| io_error(&source, e))?;
    if let Some(raw) = load(&dir, ".gitignore".as_ref()).map_err(|e| io_error(&source, e))? {
        search
            .add_patterns_buffer(&raw.bytes, &source, Some(root), Default::default())
            .map_err(|e| io_error(&source, e))?;
    }
    Ok(())
}

fn check_protection(
    root: &Path,
    local: &FileTarget,
    mut search: Search,
    policy: &RepositoryCase<'_>,
) -> Result<(), SettingsError> {
    local.recheck()?;
    let relative = local.path().strip_prefix(root).map_err(|_| {
        SettingsError::InvalidTarget(
            "the local settings file is outside the project covered by .gitignore".into(),
        )
    })?;
    let mut directory = PathBuf::from(root);
    let mut path = Vec::new();
    // A case difference on a parent may disappear at the file (e.g. both modes
    // exclude the file). Resolve Git configuration only when the outcome differs.
    let mut checking = match policy.resolved.get() {
        Some(case) => vec![case],
        None => vec![Case::Sensitive, Case::Fold],
    };
    let mut parts = relative.iter().peekable();
    while let Some(part) = parts.next() {
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(part.as_encoded_bytes());
        let is_dir = parts.peek().is_some();
        // Git stops before opening deeper ignore files if the directory itself is excluded.
        checking.retain(|case| !ignored(&search, &path, is_dir, *case));
        if checking.is_empty() {
            return Ok(());
        }
        if is_dir {
            directory.push(part);
            if let Err(error) = add_nested_patterns(&mut search, root, &directory) {
                // An unreadable ignore file only matters in modes that enter this directory.
                return if policy.matches(|case| !checking.contains(&case))? {
                    Ok(())
                } else {
                    Err(error)
                };
            }
        }
    }
    if policy.matches(|case| !checking.contains(&case))? {
        return Ok(());
    }
    Err(SettingsError::InvalidTarget(format!(
        "project ignore rules do not cover the saved local file {}",
        relative.display()
    )))
}

/// Preserve unrelated bytes and existing line endings in existing rules.
pub fn ensure_gitignore(root: &Path) -> Result<(), SettingsError> {
    ensure_local_gitignored(root, &FileTarget::resolve(root, Path::new(RULE))?, RULE)
}

pub(crate) fn ensure_local_gitignored(
    root: &Path,
    local: &FileTarget,
    rule: &str,
) -> Result<(), SettingsError> {
    let root = fs::canonicalize(root).map_err(|e| io_error(root, e))?;
    let root = root.as_path();
    let policy = RepositoryCase {
        root,
        resolved: Cell::new(None),
    };
    let target = FileTarget::resolve(root, Path::new(".gitignore"))?;
    if target.path() != root.join(".gitignore") {
        return Err(SettingsError::InvalidTarget(
            ".gitignore points to another file".into(),
        ));
    }
    let dir = Directory::open(target.parent(), false).map_err(|e| io_error(target.path(), e))?;
    let _lock = acquire(&dir, target.name(), Duration::from_secs(5))
        .map_err(|e| io_error(target.path(), e))?;
    target.recheck()?;
    let raw = load(&dir, target.name()).map_err(|e| io_error(target.path(), e))?;
    let original = raw.as_ref().map_or(&[][..], |r| r.bytes.as_slice());
    let search = root_patterns(root, original)?;
    let data = updated_rules(original, &search, &policy, rule)?;
    let Some(data) = data else {
        return checked_entry(&dir, &target, |live| {
            let bytes = live.map_or(&[][..], |r| r.bytes.as_slice());
            check_protection(root, local, root_patterns(root, bytes)?, &policy)
        });
    };
    check_protection(root, local, root_patterns(root, &data)?, &policy)?;
    let _edit_guard = if let Some(r) = &raw {
        if r.file
            .metadata()
            .map_err(|e| io_error(target.path(), e))?
            .permissions()
            .readonly()
        {
            return Err(io_error(
                target.path(),
                std::io::ErrorKind::PermissionDenied.into(),
            ));
        }
        Some(
            dir.open_edit(target.name())
                .map_err(|e| io_error(target.path(), e))?,
        )
    } else {
        None
    };
    // Opening the Windows ACL probe can advance ChangeTime. Refresh the
    // pre-staging baseline while still rejecting an external content change.
    let baseline = load(&dir, target.name()).map_err(|e| io_error(target.path(), e))?;
    if baseline.as_ref().map(|r| &r.bytes) != raw.as_ref().map(|r| &r.bytes) {
        return Err(SettingsError::SourceBusy(
            ".gitignore changed before staging".into(),
        ));
    }
    let raw = baseline;
    let staged = publish::stage(&dir, raw.as_ref().map(|r| &r.file), &data)
        .map_err(|e| io_error(target.path(), e))?;
    checked_entry(&dir, &target, |current| {
        if current.map(|r| (&r.bytes, &r.stamp)) != raw.as_ref().map(|r| (&r.bytes, &r.stamp)) {
            return Err(SettingsError::SourceBusy(
                ".gitignore changed before saving the local settings rule".into(),
            ));
        }
        Ok(())
    })?;
    staged
        .publish(target.name(), raw.is_some())
        .map_err(|e| match e {
            publish::Failure::Atomic(e) => io_error(target.path(), e),
            publish::Failure::After(stage) => {
                SettingsError::Storage(format!(".gitignore outcome unconfirmed at {stage}"))
            }
        })?;
    checked_entry(&dir, &target, |live| {
        if live.map(|r| &r.bytes) != Some(&data) {
            return Err(SettingsError::Storage(
                ".gitignore save unconfirmed at read-back".into(),
            ));
        }
        check_protection(root, local, root_patterns(root, &data)?, &policy)
    })
}
